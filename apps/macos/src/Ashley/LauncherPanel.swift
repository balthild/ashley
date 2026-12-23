import AppKit
import AshleyBridge
import SwiftUI

@MainActor
final class LauncherPanel: NSPanel {
	/// Fraction down from the top of the cursor screen's visible frame where the
	/// panel's top edge anchors when summoned.
	private static let topAnchorRatio: CGFloat = 0.22

	static let searchBarHeight: CGFloat = 60
	static let footerBarHeight: CGFloat = 32
	static let actionMenuBottomPadding: CGFloat = 38
	private static let chromeDividerHeight: CGFloat = 2
	private static let emptyListHeight: CGFloat = 100
	private static let actionMenuTopGap: CGFloat = 8

	static let compactSize = NSSize(width: 680, height: searchBarHeight)
	static let maxExpandedListSize = NSSize(width: 680, height: 440)
	static let expandedSplitSize = NSSize(width: 780, height: 460)

	private let controller: LauncherController
	private var keyMonitor: Any?

	private var currentTier: WindowTier = .compact
	private var currentHasDetailPane = false
	private var currentResultCount = 0
	private var currentListLayoutKey: ListLayoutKey?
	private var currentEstimatedListHeight: CGFloat = 0
	private var measuredListHeight: CGFloat?

	private var currentActionMenuOpen = false
	private var currentActionMenuLayoutKey: ActionMenuLayoutKey?
	private var currentEstimatedActionMenuHeight: CGFloat = 0
	private var measuredActionMenuHeight: CGFloat?

	private var pendingAsyncResizeTarget: NSSize?

	init(controller: LauncherController) {
		self.controller = controller
		let contentRect = NSRect(origin: .zero, size: Self.compactSize)

		// `.titled` and `.fullSizeContentView` are required to keep the native window rim highlight
		// and rounded-corner clipping for `.behindWindow` materials. The title bar and window buttons
		// are hidden below so the panel still presents as a floating launcher card.
		super.init(
			contentRect: contentRect,
			styleMask: [.titled, .fullSizeContentView, .nonactivatingPanel],
			backing: .buffered,
			defer: false
		)

		isFloatingPanel = true
		level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.mainMenuWindow)) + 1)
		collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
		titlebarAppearsTransparent = true
		titleVisibility = .hidden
		for button in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] {
			standardWindowButton(button)?.isHidden = true
		}
		hasShadow = true
		isMovableByWindowBackground = true
		canHide = false
		hidesOnDeactivate = false
		isReleasedWhenClosed = false

		let hostingView = NSHostingView(rootView: ContentView(controller: controller))
		// `.fullSizeContentView` makes AppKit report the hidden title bar as a safe-area inset,
		// which SwiftUI honours with empty space at the top unless cleared here.
		hostingView.safeAreaRegions = []
		// `LauncherPanel` owns window sizing directly; clearing hosting-view sizing constraints
		// keeps stale SwiftUI min/max constraints from resisting dynamic height shrinks.
		hostingView.sizingOptions = []

		if #available(macOS 26.0, *) {
			// Adopt native Liquid Glass on macOS 26+, embedding the SwiftUI host via
			// `NSGlassEffectView.contentView` so glass z-ordering stays intact.
			isOpaque = false
			backgroundColor = .clear
			let glassView = NSGlassEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			glassView.contentView = hostingView
			contentView = glassView
		} else {
			// On macOS 15, an opaque titled window preserves the native rim highlight while
			// letting a `.behindWindow` `NSVisualEffectView` (`.popover`) clip cleanly to
			// the window shape and stay legible over dark windows.
			isOpaque = true
			backgroundColor = .windowBackgroundColor

			let visualEffect = NSVisualEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			visualEffect.material = .popover
			visualEffect.blendingMode = .behindWindow
			visualEffect.state = .active

			hostingView.frame = visualEffect.bounds
			hostingView.autoresizingMask = [.width, .height]
			visualEffect.addSubview(hostingView)

			contentView = visualEffect
		}
		installKeyMonitor()
	}

	override var canBecomeKey: Bool { true }

	/// Removes the local keyboard monitor before teardown.
	func teardown() {
		if let monitor = keyMonitor {
			NSEvent.removeMonitor(monitor)
			keyMonitor = nil
		}
	}

	/// Positions the panel horizontally centered on the screen containing the
	/// current mouse cursor, anchored near the upper third so expanding grows
	/// downward cleanly across multi-monitor setups.
	func positionOnCursorScreen() {
		let mouseLocation = NSEvent.mouseLocation
		let targetScreen =
			NSScreen.screens.first(where: { NSMouseInRect(mouseLocation, $0.frame, false) })
			?? NSScreen.main
			?? NSScreen.screens.first
		guard let visibleFrame = targetScreen?.visibleFrame else {
			center()
			return
		}

		let width = frame.width
		let height = frame.height
		let x = visibleFrame.midX - (width / 2)
		let topY = visibleFrame.maxY - (visibleFrame.height * Self.topAnchorRatio)
		let y = max(visibleFrame.minY, topY - height)
		setFrameOrigin(NSPoint(x: round(x), y: round(y)))
	}

	/// Updates the panel size for `viewState` and `config` while preserving the
	/// top anchor and horizontal center.
	///
	/// Compact mode uses `compactSize`, split detail mode uses `expandedSplitSize`,
	/// and expanded list mode adapts its height to fit the current results (and open
	/// action menu) up to `maxExpandedListSize.height`.
	func applyLayout(for viewState: ViewState, config: Config) {
		currentTier = viewState.windowTier
		currentHasDetailPane = viewState.detailPane != nil
		currentResultCount = viewState.results.count

		let nextListKey: ListLayoutKey? =
			if viewState.windowTier == .expanded && viewState.detailPane == nil
				&& !viewState.results.isEmpty
			{
				ListLayoutKey(rows: viewState.results, config: config)
			} else {
				nil
			}
		if nextListKey != currentListLayoutKey {
			currentListLayoutKey = nextListKey
			measuredListHeight = nil
			currentEstimatedListHeight =
				nextListKey == nil
				? 0 : ResultListMetrics.estimatedHeight(for: viewState.results, config: config)
		}

		currentActionMenuOpen = viewState.actionMenu.open
		let nextMenuKey: ActionMenuLayoutKey? =
			viewState.actionMenu.open ? ActionMenuLayoutKey(menu: viewState.actionMenu) : nil
		if nextMenuKey != currentActionMenuLayoutKey {
			currentActionMenuLayoutKey = nextMenuKey
			measuredActionMenuHeight = nil
			currentEstimatedActionMenuHeight =
				viewState.actionMenu.open
				? Self.estimatedActionMenuHeight(for: viewState.actionMenu) : 0
		}

		pendingAsyncResizeTarget = nil
		resizeKeepingTopCenterAnchor(to: resolvedPanelSize())
	}

	/// Refines panel height using the actual SwiftUI-measured list content height.
	func updateMeasuredListHeight(_ height: CGFloat, for key: ListLayoutKey) {
		guard key == currentListLayoutKey else { return }
		guard measuredListHeight != height else { return }
		measuredListHeight = height
		scheduleResizeKeepingTopCenterAnchor(to: resolvedPanelSize())
	}

	/// Refines panel height using the actual SwiftUI-measured action menu height.
	func updateMeasuredActionMenuHeight(_ height: CGFloat, for key: ActionMenuLayoutKey) {
		guard key == currentActionMenuLayoutKey else { return }
		guard measuredActionMenuHeight != height else { return }
		measuredActionMenuHeight = height
		scheduleResizeKeepingTopCenterAnchor(to: resolvedPanelSize())
	}

	/// Resizes the panel while keeping its top edge and horizontal midpoint fixed.
	func resizeKeepingTopCenterAnchor(to newSize: NSSize) {
		guard frame.size != newSize else { return }
		var next = frame
		let topY = next.maxY
		let midX = next.midX
		next.size = newSize
		next.origin.x = round(midX - (newSize.width / 2))
		next.origin.y = round(topY - newSize.height)
		setFrame(next, display: true)
	}

	private func resolvedPanelSize() -> NSSize {
		switch currentTier {
		case .compact:
			return Self.compactSize
		case .expanded:
			if currentHasDetailPane {
				return Self.expandedSplitSize
			}
			let chromeHeight =
				Self.searchBarHeight + Self.chromeDividerHeight + Self.footerBarHeight
			let listHeight: CGFloat =
				if currentResultCount == 0 {
					Self.emptyListHeight
				} else {
					measuredListHeight ?? currentEstimatedListHeight
				}
			var desiredHeight = chromeHeight + listHeight

			if currentActionMenuOpen {
				let menuHeight = measuredActionMenuHeight ?? currentEstimatedActionMenuHeight
				let menuRequiredHeight =
					Self.searchBarHeight + 1 + Self.actionMenuTopGap + menuHeight
					+ Self.actionMenuBottomPadding
				desiredHeight = max(desiredHeight, menuRequiredHeight)
			}

			let clampedHeight = min(
				Self.maxExpandedListSize.height,
				max(Self.compactSize.height, ceil(desiredHeight))
			)
			return NSSize(width: Self.maxExpandedListSize.width, height: clampedHeight)
		}
	}

	private static func estimatedActionMenuHeight(for menu: ActionMenuView) -> CGFloat {
		let listHeight: CGFloat =
			if menu.items.isEmpty {
				52
			} else {
				min(200, CGFloat(menu.items.count) * 30 + 12)
			}
		return listHeight + 1 + 32
	}

	/// Defers `setFrame` out of SwiftUI's `onGeometryChange` layout pass to avoid
	/// re-entrant AppKit window layout while coalescing multiple updates per turn.
	private func scheduleResizeKeepingTopCenterAnchor(to newSize: NSSize) {
		guard frame.size != newSize else {
			pendingAsyncResizeTarget = nil
			return
		}
		let shouldSchedule = pendingAsyncResizeTarget == nil
		pendingAsyncResizeTarget = newSize
		guard shouldSchedule else { return }
		DispatchQueue.main.async { [weak self] in
			guard let self, let target = self.pendingAsyncResizeTarget else { return }
			self.pendingAsyncResizeTarget = nil
			self.resizeKeepingTopCenterAnchor(to: target)
		}
	}

	/// Summons the panel on the cursor's screen and makes it key.
	func showOnCursorScreen() {
		positionOnCursorScreen()
		makeKeyAndOrderFront(nil)
	}

	private func installKeyMonitor() {
		keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
			guard let self, self.isKeyWindow else { return event }
			if let editor = self.firstResponder as? NSTextView, editor.hasMarkedText() {
				return event
			}
			let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
			let chars = event.charactersIgnoringModifiers?.lowercased() ?? ""

			if flags == [.command], chars == "k" {
				self.controller.dispatch(.toggleActionMenu)
				return nil
			}
			if flags == [.control], chars == "n" {
				self.controller.dispatch(.moveSelection(delta: 1))
				return nil
			}
			if flags == [.control], chars == "p" {
				self.controller.dispatch(.moveSelection(delta: -1))
				return nil
			}
			if flags == [.command], chars == "," {
				self.controller.dispatch(.openSettings)
				return nil
			}
			if flags == [.command], event.keyCode == 36 {
				self.controller.dispatch(
					.triggerAction(actionId: "path.reveal", nowSecs: LauncherController.nowSecs())
				)
				return nil
			}
			if flags == [.command, .shift], chars == "c" {
				self.triggerCopyShortcut()
				return nil
			}
			return event
		}
	}

	private func triggerCopyShortcut() {
		let now = LauncherController.nowSecs()
		let view = controller.viewState
		guard let idx = view.selectedIndex.map(Int.init), view.results.indices.contains(idx) else {
			return
		}
		switch view.results[idx].kind {
		case .app, .file:
			controller.dispatch(.triggerAction(actionId: "path.copy", nowSecs: now))
		case .window:
			controller.dispatch(.triggerAction(actionId: "item.copy_title", nowSecs: now))
		case .dictionaryEntry:
			controller.dispatch(.triggerAction(actionId: "dict.copy_headword", nowSecs: now))
		case .command:
			break
		}
	}
}
