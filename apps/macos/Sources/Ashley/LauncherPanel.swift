import AppKit
import AshleyBridge
import SwiftUI

@MainActor
final class LauncherPanel: NSPanel {
	/// Fraction down from the top of the cursor screen's visible frame where the
	/// panel's top edge anchors when summoned.
	private static let topAnchorRatio: CGFloat = 0.22

	static let searchBarHeight: CGFloat = 60
	static let footerBarHeight: CGFloat = 36
	private static let chromeDividerHeight: CGFloat = 2
	private static let emptyListHeight: CGFloat = 100
	private static let maxExpandedListHeight: CGFloat = 440
	private static let expandedSplitHeight: CGFloat = 460

	private let controller: LauncherController
	let actionMenuPanel: ActionMenuPanel
	let footerMenuPanel: FooterMenuPanel
	private var keyMonitor: Any?

	private var currentPanelWidth: CGFloat
	private var currentTier: WindowTier = .compact
	private var currentHasDetailPane = false
	private var currentResultCount = 0
	private var currentListLayoutKey: ListLayoutKey?
	private var currentEstimatedListHeight: CGFloat = 0
	private var measuredListHeight: CGFloat?
	private var latestReportedListMeasurement: (key: ListLayoutKey, height: CGFloat)?

	private var pendingAsyncResizeTarget: NSSize?
	private var visibilityGeneration: UInt64 = 0

	init(controller: LauncherController) {
		self.controller = controller
		self.actionMenuPanel = ActionMenuPanel(controller: controller)
		self.footerMenuPanel = FooterMenuPanel { [weak controller] item in
			controller?.triggerFooterMenuItem(item)
		}
		let initialWidth = CGFloat(controller.config.panelWidth)
		self.currentPanelWidth = initialWidth
		let contentRect = NSRect(
			origin: .zero,
			size: NSSize(width: initialWidth, height: Self.searchBarHeight)
		)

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
		collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary, .stationary]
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

	/// Removes the local keyboard monitor and hides any child panels before teardown.
	func teardown() {
		actionMenuPanel.dismiss(from: self)
		footerMenuPanel.dismiss(from: self)
		if let monitor = keyMonitor {
			NSEvent.removeMonitor(monitor)
			keyMonitor = nil
		}
	}

	/// Hides both child menu panels and the launcher panel itself.
	///
	/// Defers input-context dismissal (`discardMarkedText` / `makeFirstResponder(nil)`)
	/// by one runloop turn so CoreAnimation commits `orderOut(nil)` immediately without
	/// blocking behind synchronous `IMKServer` XPC deactivation.
	func hidePanel() {
		actionMenuPanel.dismiss(from: self)
		footerMenuPanel.dismiss(from: self)
		pendingAsyncResizeTarget = nil
		currentListLayoutKey = nil
		measuredListHeight = nil
		currentEstimatedListHeight = 0
		visibilityGeneration &+= 1
		let generation = visibilityGeneration
		orderOut(nil)
		DispatchQueue.main.async { [weak self] in
			guard let self, self.visibilityGeneration == generation, !self.isVisible else { return }
			if let editor = self.firstResponder as? NSTextView {
				editor.inputContext?.discardMarkedText()
			}
			self.makeFirstResponder(nil)
		}
	}

	/// Computes the panel origin horizontally centered on the screen containing
	/// the current mouse cursor, anchored near the upper third so expanding grows
	/// downward cleanly across multi-monitor setups.
	private func cursorScreenOrigin(for size: NSSize) -> NSPoint? {
		let mouseLocation = NSEvent.mouseLocation
		let targetScreen =
			NSScreen.screens.first(where: { NSMouseInRect(mouseLocation, $0.frame, false) })
			?? NSScreen.main
			?? NSScreen.screens.first
		guard let visibleFrame = targetScreen?.visibleFrame else {
			return nil
		}

		let x = visibleFrame.midX - (size.width / 2)
		let topY = visibleFrame.maxY - (visibleFrame.height * Self.topAnchorRatio)
		let y = max(visibleFrame.minY, topY - size.height)
		return NSPoint(x: round(x), y: round(y))
	}

	/// Updates internal layout metrics without issuing a `setFrame` transaction.
	private func updateLayoutMetrics(for viewState: ViewState, config: Config) {
		currentPanelWidth = CGFloat(config.panelWidth)
		currentTier = viewState.windowTier
		currentHasDetailPane = viewState.detailPane != nil
		currentResultCount = viewState.results.count

		let needsMeasuredList =
			viewState.windowTier == .expanded && viewState.detailPane == nil
			&& !viewState.results.isEmpty
		if needsMeasuredList {
			let chromeHeight =
				Self.searchBarHeight + Self.chromeDividerHeight + Self.footerBarHeight
			let minListHeight = ResultListMetrics.minimumPossibleHeight(
				rowCount: viewState.results.count,
				config: config
			)
			if chromeHeight + minListHeight >= Self.maxExpandedListHeight {
				// Row count alone guarantees clamping to `maxExpandedListHeight`; skip
				// allocating `ListLayoutKey` and scanning per-row estimated heights.
				currentListLayoutKey = nil
				measuredListHeight = nil
				currentEstimatedListHeight = Self.maxExpandedListHeight - chromeHeight
			} else if currentListLayoutKey?.matches(rows: viewState.results, config: config) != true {
				let nextKey = ListLayoutKey(rows: viewState.results, config: config)
				currentListLayoutKey = nextKey
				// Reuse a measurement SwiftUI already emitted for `nextKey` before
				// `updateLayoutMetrics` ran, since `.onGeometryChange` will not re-fire
				// when its value is unchanged.
				if let latest = latestReportedListMeasurement, latest.key == nextKey {
					measuredListHeight = latest.height
				} else {
					measuredListHeight = nil
				}
				currentEstimatedListHeight = ResultListMetrics.estimatedHeight(
					for: viewState.results,
					config: config
				)
			}
		} else if currentListLayoutKey != nil {
			currentListLayoutKey = nil
			measuredListHeight = nil
			currentEstimatedListHeight = 0
		}

		pendingAsyncResizeTarget = nil
	}

	private func syncActionMenu(for viewState: ViewState) {
		if viewState.visible && viewState.actionMenu.open {
			actionMenuPanel.present(menu: viewState.actionMenu, attachedTo: self)
		} else {
			let wasMenuKey = actionMenuPanel.isKeyWindow
			actionMenuPanel.dismiss(from: self)
			if wasMenuKey && viewState.visible {
				makeKeyAndOrderFront(nil)
			}
		}
	}

	/// Shows or hides the floating bottom-left footer app menu panel.
	func syncFooterMenu(open: Bool) {
		if open && controller.viewState.visible && controller.viewState.windowTier == .expanded {
			footerMenuPanel.present(attachedTo: self)
		} else {
			let wasMenuKey = footerMenuPanel.isKeyWindow
			footerMenuPanel.dismiss(from: self)
			if wasMenuKey && controller.viewState.visible {
				makeKeyAndOrderFront(nil)
			}
		}
	}

	/// Updates the panel size for `viewState` and `config` while preserving the
	/// top anchor and horizontal center, and synchronizes the floating child
	/// `ActionMenuPanel` without stretching the launcher panel itself.
	func applyLayout(for viewState: ViewState, config: Config) {
		updateLayoutMetrics(for: viewState, config: config)
		resizeKeepingTopCenterAnchor(to: resolvedPanelSize())
		syncActionMenu(for: viewState)
	}

	/// Refines panel height using the actual SwiftUI-measured list content height.
	func updateMeasuredListHeight(_ height: CGFloat, for key: ListLayoutKey) {
		latestReportedListMeasurement = (key: key, height: height)
		guard key == currentListLayoutKey else { return }
		guard measuredListHeight != height else { return }
		measuredListHeight = height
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
		actionMenuPanel.reposition(relativeTo: self)
		footerMenuPanel.reposition(relativeTo: self)
	}

	private func resolvedPanelSize() -> NSSize {
		let width = currentPanelWidth
		switch currentTier {
		case .compact:
			return NSSize(width: width, height: Self.searchBarHeight)
		case .expanded:
			if currentHasDetailPane {
				return NSSize(width: width, height: Self.expandedSplitHeight)
			}
			let chromeHeight =
				Self.searchBarHeight + Self.chromeDividerHeight + Self.footerBarHeight
			let listHeight: CGFloat =
				if currentResultCount == 0 {
					Self.emptyListHeight
				} else {
					measuredListHeight ?? currentEstimatedListHeight
				}
			let desiredHeight = chromeHeight + listHeight

			let clampedHeight = min(
				Self.maxExpandedListHeight,
				max(Self.searchBarHeight, ceil(desiredHeight))
			)
			return NSSize(width: width, height: clampedHeight)
		}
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

	/// Sizes and positions the panel on the cursor's screen in a single frame
	/// update, flushes SwiftUI drawing, and makes it key.
	func showOnCursorScreen(for viewState: ViewState, config: Config) {
		visibilityGeneration &+= 1
		updateLayoutMetrics(for: viewState, config: config)
		let targetSize = resolvedPanelSize()
		if let targetOrigin = cursorScreenOrigin(for: targetSize) {
			let nextFrame = NSRect(origin: targetOrigin, size: targetSize)
			if frame != nextFrame {
				setFrame(nextFrame, display: false)
			}
		} else {
			if frame.size != targetSize {
				setContentSize(targetSize)
			}
			center()
		}
		// Flush pending SwiftUI layout/drawing before ordering front so the
		// panel does not briefly display its backing store from before `orderOut`.
		layoutIfNeeded()
		displayIfNeeded()
		makeKeyAndOrderFront(nil)
		syncActionMenu(for: viewState)
	}

	private func installKeyMonitor() {
		keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
			guard let self else { return event }
			if self.footerMenuPanel.isKeyWindow {
				return self.handleFooterMenuKeyDown(event)
			}
			// Discard stray keystrokes delivered to our panel during the dismissal turn
			// before the deferred field-editor teardown finishes.
			if event.window === self && !self.controller.viewState.visible {
				return nil
			}
			let activeWindow: NSWindow? =
				if self.isKeyWindow {
					self
				} else if self.actionMenuPanel.isKeyWindow {
					self.actionMenuPanel
				} else {
					nil
				}
			guard let activeWindow else { return event }
			if let editor = activeWindow.firstResponder as? NSTextView, editor.hasMarkedText() {
				return event
			}
			let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
			let chars = event.charactersIgnoringModifiers?.lowercased() ?? ""

			if flags == [.command], chars == "k" {
				self.controller.dispatch(.toggleActionMenu)
				return nil
			}
			if flags == [.control], chars == "n" {
				self.controller.dispatch(.navigate(delta: 1))
				return nil
			}
			if flags == [.control], chars == "p" {
				self.controller.dispatch(.navigate(delta: -1))
				return nil
			}
			if flags == [.command], chars == "," {
				self.controller.openSettings(group: nil)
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

	private func handleFooterMenuKeyDown(_ event: NSEvent) -> NSEvent? {
		let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
		let chars = event.charactersIgnoringModifiers?.lowercased() ?? ""

		if event.keyCode == 53 {
			controller.closeFooterMenu()
			return nil
		}
		if event.keyCode == 125 || (flags == [.control] && chars == "n") {
			footerMenuPanel.navigate(delta: 1)
			return nil
		}
		if event.keyCode == 126 || (flags == [.control] && chars == "p") {
			footerMenuPanel.navigate(delta: -1)
			return nil
		}
		if event.keyCode == 36 || event.keyCode == 76 {
			footerMenuPanel.confirmSelection()
			return nil
		}
		if flags == [.command], chars == "," {
			controller.triggerFooterMenuItem(.settings)
			return nil
		}
		if flags == [.command], chars == "k" {
			controller.closeFooterMenu()
			controller.dispatch(.toggleActionMenu)
			return nil
		}
		return event
	}

	private func triggerCopyShortcut() {
		let now = LauncherController.nowSecs()
		let view = controller.viewState
		guard let idx = view.selectedIndex.map(Int.init), view.results.indices.contains(idx) else {
			return
		}
		switch view.results[idx].kind {
		case .app, .file, .disk:
			controller.dispatch(.triggerAction(actionId: "path.copy", nowSecs: now))
		case .window:
			controller.dispatch(.triggerAction(actionId: "item.copy_title", nowSecs: now))
		case .dictionaryEntry:
			controller.dispatch(.triggerAction(actionId: "dict.copy_headword", nowSecs: now))
		case .calculator:
			controller.dispatch(.triggerAction(actionId: "calc.copy_value", nowSecs: now))
		case .systemSetting:
			controller.dispatch(.triggerAction(actionId: "url.copy", nowSecs: now))
		case .command:
			break
		}
	}
}
