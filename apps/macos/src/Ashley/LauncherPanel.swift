import AppKit
import SwiftUI

@MainActor
final class LauncherPanel: NSPanel {
	/// Fraction down from the top of the cursor screen's visible frame where the
	/// panel's top edge anchors when summoned.
	private static let topAnchorRatio: CGFloat = 0.22

	init(contentRect: NSRect) {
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
		// An opaque window preserves the native rim highlight while still letting a `.behindWindow`
		// `NSVisualEffectView` composite desktop content behind the panel.
		isOpaque = true
		backgroundColor = .windowBackgroundColor
		hasShadow = true
		isMovableByWindowBackground = true
		hidesOnDeactivate = false
		isReleasedWhenClosed = false

		// Do not apply `layer.cornerRadius`: the titled window clips the `.behindWindow` material to
		// its own rounded shape.
		let visualEffect = NSVisualEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
		visualEffect.material = .hudWindow
		visualEffect.blendingMode = .behindWindow
		visualEffect.state = .active

		let hostingView = NSHostingView(rootView: ContentView())
		// `.fullSizeContentView` makes AppKit report the hidden title bar as a safe-area inset,
		// which SwiftUI honours with empty space at the top unless cleared here.
		hostingView.safeAreaRegions = []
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

	override var canBecomeKey: Bool { true }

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

	/// Resizes the panel while keeping its top edge fixed so compact-to-expanded
	/// tier transitions do not shift the search bar vertically.
	func resizeKeepingTopAnchor(to newSize: NSSize) {
		var next = frame
		let topY = next.maxY
		next.size = newSize
		next.origin.y = topY - newSize.height
		setFrame(next, display: true)
	}

	/// Summons the panel on the cursor's screen and makes it key.
	func showOnCursorScreen() {
		positionOnCursorScreen()
		makeKeyAndOrderFront(nil)
	}

	/// Toggles panel visibility between shown on the cursor screen and hidden.
	func toggleVisibility() {
		if isVisible {
			orderOut(nil)
		} else {
			showOnCursorScreen()
		}
	}
}
