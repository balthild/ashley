import AppKit
import AshleyBridge
import SwiftUI

@MainActor
final class LauncherPanel: NSPanel {
	/// Fraction down from the top of the cursor screen's visible frame where the
	/// panel's top edge anchors when summoned.
	private static let topAnchorRatio: CGFloat = 0.22

	static let compactSize = NSSize(width: 680, height: 60)
	static let expandedListSize = NSSize(width: 680, height: 440)
	static let expandedSplitSize = NSSize(width: 780, height: 460)

	private let controller: LauncherController
	private var keyMonitor: Any?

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
			// letting a `.behindWindow` `NSVisualEffectView` clip cleanly to the window shape.
			isOpaque = true
			backgroundColor = .windowBackgroundColor

			let visualEffect = NSVisualEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			visualEffect.material = .hudWindow
			visualEffect.blendingMode = .behindWindow
			visualEffect.state = .active

			hostingView.translatesAutoresizingMaskIntoConstraints = false
			visualEffect.addSubview(hostingView)
			NSLayoutConstraint.activate([
				hostingView.leadingAnchor.constraint(equalTo: visualEffect.leadingAnchor),
				hostingView.trailingAnchor.constraint(equalTo: visualEffect.trailingAnchor),
				hostingView.topAnchor.constraint(equalTo: visualEffect.topAnchor),
				hostingView.bottomAnchor.constraint(equalTo: visualEffect.bottomAnchor),
			])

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

	/// Snaps the panel to one of the discrete size tiers while preserving the
	/// top anchor and horizontal center.
	func applyWindowTier(_ tier: WindowTier, hasDetailPane: Bool) {
		let targetSize: NSSize
		switch tier {
		case .compact:
			targetSize = Self.compactSize
		case .expanded:
			targetSize = hasDetailPane ? Self.expandedSplitSize : Self.expandedListSize
		}
		resizeKeepingTopCenterAnchor(to: targetSize)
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
