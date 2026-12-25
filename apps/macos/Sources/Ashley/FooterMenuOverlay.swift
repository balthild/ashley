import AppKit
import AshleyBridge
import Observation
import SwiftUI

/// Menu items displayed in the bottom-left footer app menu panel.
enum FooterMenuItem: Int, CaseIterable, Identifiable {
	case settings
	case about
	case quit

	var id: Int { rawValue }

	var title: String {
		switch self {
		case .settings: return "Settings"
		case .about: return "About"
		case .quit: return "Quit Ashley"
		}
	}

	var symbolName: String {
		switch self {
		case .settings: return "gearshape"
		case .about: return "info.circle"
		case .quit: return "power"
		}
	}

	var shortcut: String? {
		switch self {
		case .settings: return "⌘,"
		case .about, .quit: return nil
		}
	}

	var destructive: Bool {
		self == .quit
	}
}

@MainActor
@Observable
final class FooterMenuState {
	var selectedItem: FooterMenuItem?
	private(set) var presentationID: UInt64 = 0

	func reset() {
		selectedItem = nil
		presentationID &+= 1
	}

	func moveSelection(delta: Int) {
		let items = FooterMenuItem.allCases
		guard !items.isEmpty else { return }
		guard let current = selectedItem, let index = items.firstIndex(of: current) else {
			selectedItem = delta >= 0 ? items.first : items.last
			return
		}
		let nextIndex = (index + delta + items.count) % items.count
		selectedItem = items[nextIndex]
	}
}

/// Child `NSPanel` hosting the bottom-left footer app menu outside `LauncherPanel`,
/// matching `ActionMenuPanel`'s material, shadow, and non-activating floating behavior.
@MainActor
final class FooterMenuPanel: NSPanel {
	static let menuWidth: CGFloat = 196
	private static let leadingInset: CGFloat = 8
	private static let bottomInset: CGFloat = LauncherPanel.footerBarHeight + 1 + 8
	private static let estimatedHeight: CGFloat = 113

	private let menuState = FooterMenuState()
	private let onSelectItem: (FooterMenuItem) -> Void
	private weak var anchorParent: LauncherPanel?
	private var measuredHeight: CGFloat?
	private var pendingAsyncResizeHeight: CGFloat?

	init(onSelectItem: @escaping (FooterMenuItem) -> Void) {
		self.onSelectItem = onSelectItem
		let initialSize = NSSize(width: Self.menuWidth, height: Self.estimatedHeight)
		let contentRect = NSRect(origin: .zero, size: initialSize)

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
		isMovableByWindowBackground = false
		canHide = false
		hidesOnDeactivate = false
		isReleasedWhenClosed = false

		let hostingView = NSHostingView(
			rootView: FooterMenuOverlay(
				state: menuState,
				onTriggerItem: { [weak self] item in
					self?.onSelectItem(item)
				},
				onHeightChange: { [weak self] height in
					self?.updateMeasuredHeight(height)
				}
			)
		)
		hostingView.safeAreaRegions = []
		hostingView.sizingOptions = []

		if #available(macOS 26.0, *) {
			isOpaque = false
			backgroundColor = .clear
			let glassView = NSGlassEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			glassView.contentView = hostingView
			contentView = glassView
		} else {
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
	}

	override var canBecomeKey: Bool { true }

	/// Presents the floating menu anchored to the bottom-left of `parent`, above the footer bar.
	func present(attachedTo parent: LauncherPanel) {
		anchorParent = parent
		menuState.reset()
		pendingAsyncResizeHeight = nil
		applyAnchoredFrame(relativeTo: parent, height: resolvedHeight())

		let wasVisible = isVisible
		if self.parent !== parent {
			parent.addChildWindow(self, ordered: .above)
		}
		if !wasVisible || !isKeyWindow {
			makeKeyAndOrderFront(nil)
		}
	}

	/// Re-anchors the menu when the parent panel resizes while the menu is open.
	func reposition(relativeTo parent: LauncherPanel) {
		guard isVisible else { return }
		anchorParent = parent
		applyAnchoredFrame(relativeTo: parent, height: resolvedHeight())
	}

	/// Detaches and hides the floating footer menu panel.
	func dismiss(from parent: LauncherPanel) {
		pendingAsyncResizeHeight = nil
		menuState.reset()
		if self.parent === parent {
			parent.removeChildWindow(self)
		}
		if isVisible {
			orderOut(nil)
		}
	}

	/// Moves keyboard selection within the open footer menu.
	func navigate(delta: Int) {
		menuState.moveSelection(delta: delta)
	}

	/// Activates the currently highlighted menu item, if any.
	func confirmSelection() {
		guard let selected = menuState.selectedItem else { return }
		onSelectItem(selected)
	}

	private func updateMeasuredHeight(_ height: CGFloat) {
		guard measuredHeight != height else { return }
		measuredHeight = height

		let targetHeight = resolvedHeight()
		guard abs(frame.height - targetHeight) > 0.5 else {
			pendingAsyncResizeHeight = nil
			return
		}
		let shouldSchedule = pendingAsyncResizeHeight == nil
		pendingAsyncResizeHeight = targetHeight
		guard shouldSchedule else { return }
		DispatchQueue.main.async { [weak self] in
			guard let self, let height = self.pendingAsyncResizeHeight else { return }
			self.pendingAsyncResizeHeight = nil
			guard self.isVisible, let parent = self.anchorParent else { return }
			self.applyAnchoredFrame(relativeTo: parent, height: height)
		}
	}

	private func resolvedHeight() -> CGFloat {
		ceil(measuredHeight ?? Self.estimatedHeight)
	}

	private func applyAnchoredFrame(relativeTo parent: LauncherPanel, height: CGFloat) {
		let parentFrame = parent.frame
		let size = NSSize(width: Self.menuWidth, height: height)
		var x = round(parentFrame.minX + Self.leadingInset)
		var y = round(parentFrame.minY + Self.bottomInset)

		if let visibleFrame = parent.screen?.visibleFrame {
			x = min(max(x, visibleFrame.minX), visibleFrame.maxX - size.width)
			if y + size.height > visibleFrame.maxY {
				y = max(visibleFrame.minY, visibleFrame.maxY - size.height)
			}
		}

		let nextFrame = NSRect(origin: NSPoint(x: x, y: y), size: size)
		if frame != nextFrame {
			setFrame(nextFrame, display: true)
		}
	}
}

/// Floating app menu overlay anchored to the bottom-left footer button.
struct FooterMenuOverlay: View {
	let state: FooterMenuState
	let onTriggerItem: (FooterMenuItem) -> Void
	let onHeightChange: (CGFloat) -> Void

	@State private var hoveredItem: FooterMenuItem?

	var body: some View {
		VStack(spacing: 2) {
			menuRow(.settings)
			menuRow(.about)

			Rectangle()
				.fill(PanelPalette.divider)
				.frame(height: 1)
				.padding(.horizontal, 6)
				.padding(.vertical, 3)

			menuRow(.quit)
		}
		.padding(6)
		.frame(maxWidth: .infinity, alignment: .top)
		.background(PanelPalette.backdropFill)
		.onGeometryChange(for: CGFloat.self) { proxy in
			ceil(proxy.size.height)
		} action: { height in
			onHeightChange(height)
		}
		.onChange(of: state.presentationID) { _, _ in
			hoveredItem = nil
		}
	}

	private func menuRow(_ item: FooterMenuItem) -> some View {
		let isSelected = state.selectedItem == item
		let isHovered = hoveredItem == item

		return HStack(spacing: 8) {
			Image(systemName: item.symbolName)
				.font(.system(size: 13, weight: .medium))
				.foregroundStyle(item.destructive ? Color.red : PanelPalette.icon)
				.frame(width: 16, alignment: .center)

			Text(item.title)
				.font(.system(size: 13, weight: isSelected ? .medium : .regular))
				.foregroundStyle(item.destructive ? Color.red : Color.primary)
				.lineLimit(1)

			Spacer(minLength: 12)

			if let shortcut = item.shortcut {
				Text(shortcut)
					.font(.system(size: 11, weight: .medium, design: .monospaced))
					.foregroundStyle(PanelPalette.secondaryText)
			}
		}
		.padding(.horizontal, 10)
		.padding(.vertical, 6)
		.background(
			RoundedRectangle(cornerRadius: 6, style: .continuous)
				.fill(
					isSelected
						? PanelPalette.selectionFill
						: (isHovered ? PanelPalette.hoverFill : Color.clear)
				)
		)
		.contentShape(Rectangle())
		.onHover { hovering in
			if hovering {
				hoveredItem = item
			} else if hoveredItem == item {
				hoveredItem = nil
			}
		}
		.onTapGesture {
			onTriggerItem(item)
		}
	}
}
