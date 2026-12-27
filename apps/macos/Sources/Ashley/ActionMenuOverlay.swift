import AppKit
import AshleyBridge
import SwiftUI

/// Layout key identifying the items rendered inside `ActionMenuOverlay`.
struct ActionMenuLayoutKey: Equatable, Sendable {
	let itemIDs: [String]

	init(menu: ActionMenuView) {
		self.itemIDs = menu.items.map(\.id)
	}
}

/// Child `NSPanel` hosting the `Cmd+K` context action menu outside `LauncherPanel`
/// so short result lists are never stretched vertically to make room for the menu.
@MainActor
final class ActionMenuPanel: NSPanel {
	static let menuWidth: CGFloat = 260
	static let maxListHeight: CGFloat = 200
	static let filterBarHeight: CGFloat = 32
	private static let dividerHeight: CGFloat = 1
	private static let emptyListHeight: CGFloat = 52
	private static let trailingInset: CGFloat = 6
	private static let bottomInset: CGFloat = LauncherPanel.footerBarHeight + 1 + 6

	private weak var anchorParent: LauncherPanel?
	private let filterFieldEditor = LauncherFieldEditor()
	private var currentLayoutKey: ActionMenuLayoutKey?
	private var currentEstimatedListHeight: CGFloat = 0
	private var measuredListHeight: CGFloat?
	private var latestReportedMeasurement: (key: ActionMenuLayoutKey, height: CGFloat)?
	private var pendingAsyncResizeHeight: CGFloat?
	private var postPresentActivationTask: Task<Void, Never>?
	private var visibilityGeneration: UInt64 = 0

	init(controller: LauncherController) {
		let initialSize = NSSize(
			width: Self.menuWidth,
			height: Self.emptyListHeight + Self.dividerHeight + Self.filterBarHeight
		)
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
			rootView: ActionMenuPanelContent(
				controller: controller,
				onListHeightChange: { [weak self] height, key in
					self?.updateMeasuredListHeight(height, for: key)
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

	/// Returns the action menu's dedicated field editor for its filter input.
	func fieldEditor(for client: Any?) -> NSTextView? {
		guard client is NSTextField else { return nil }
		return filterFieldEditor
	}

	/// Presents or updates the floating menu anchored to the bottom-right corner
	/// of `parent`'s scrollable result area, extending upward as needed.
	func present(menu: ActionMenuView, attachedTo parent: LauncherPanel) {
		postPresentActivationTask?.cancel()
		postPresentActivationTask = nil
		visibilityGeneration &+= 1
		let generation = visibilityGeneration
		anchorParent = parent
		let nextKey = ActionMenuLayoutKey(menu: menu)
		if nextKey != currentLayoutKey {
			currentLayoutKey = nextKey
			if let latest = latestReportedMeasurement, latest.key == nextKey {
				measuredListHeight = latest.height
			} else {
				measuredListHeight = nil
			}
			currentEstimatedListHeight = Self.estimatedListHeight(for: menu)
		}

		pendingAsyncResizeHeight = nil
		applyAnchoredFrame(relativeTo: parent, height: resolvedHeight())

		let wasVisible = isVisible
		if self.parent !== parent {
			parent.addChildWindow(self, ordered: .above)
		}
		if !wasVisible || !isKeyWindow {
			filterFieldEditor.armKeyFocusActivationIfNeeded()
			makeKeyAndOrderFront(nil)
			postPresentActivationTask = Task { @MainActor [weak self] in
				try? await Task.sleep(for: .milliseconds(15))
				guard let self, !Task.isCancelled, self.visibilityGeneration == generation else {
					return
				}
				self.filterFieldEditor.activateInputContextIfNeeded()
			}
		}
	}

	/// Re-anchors the menu when the parent panel resizes while the menu is open.
	func reposition(relativeTo parent: LauncherPanel) {
		guard isVisible else { return }
		anchorParent = parent
		applyAnchoredFrame(relativeTo: parent, height: resolvedHeight())
	}

	/// Detaches and hides the floating action menu panel.
	func dismiss(from parent: LauncherPanel, deferEditorCleanupToParent: Bool = false) {
		postPresentActivationTask?.cancel()
		postPresentActivationTask = nil
		pendingAsyncResizeHeight = nil
		currentLayoutKey = nil
		measuredListHeight = nil
		currentEstimatedListHeight = 0
		if self.parent === parent {
			parent.removeChildWindow(self)
		}
		let wasVisible = isVisible
		visibilityGeneration &+= 1
		let generation = visibilityGeneration
		if wasVisible {
			orderOut(nil)
		}
		guard !deferEditorCleanupToParent else { return }
		if wasVisible {
			DispatchQueue.main.async { [weak self] in
				guard let self, self.visibilityGeneration == generation, !self.isVisible else {
					return
				}
				self.clearFilterEditorNow()
			}
		} else {
			clearFilterEditorNow()
		}
	}

	/// Clears any uncommitted IME composition and filter text while keeping the
	/// filter field editor attached for instant reactivation.
	func clearFilterEditorNow() {
		filterFieldEditor.clearSessionText()
	}

	/// Detaches the filter field editor during application termination.
	func detachFieldEditorForTermination() {
		filterFieldEditor.detachForTermination()
	}

	private func updateMeasuredListHeight(_ height: CGFloat, for key: ActionMenuLayoutKey) {
		latestReportedMeasurement = (key: key, height: height)
		guard key == currentLayoutKey else { return }
		guard measuredListHeight != height else { return }
		measuredListHeight = height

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
		let listHeight = min(
			Self.maxListHeight,
			measuredListHeight ?? currentEstimatedListHeight
		)
		return ceil(listHeight + Self.dividerHeight + Self.filterBarHeight)
	}

	private func applyAnchoredFrame(relativeTo parent: LauncherPanel, height: CGFloat) {
		let parentFrame = parent.frame
		let size = NSSize(width: Self.menuWidth, height: height)
		var x = round(parentFrame.maxX - Self.trailingInset - size.width)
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

	private static func estimatedListHeight(for menu: ActionMenuView) -> CGFloat {
		if menu.items.isEmpty {
			return emptyListHeight
		}
		return min(maxListHeight, CGFloat(menu.items.count) * 30 + 12)
	}
}

private struct ActionMenuPanelContent: View {
	let controller: LauncherController
	let onListHeightChange: (CGFloat, ActionMenuLayoutKey) -> Void
	@State private var focusToken = 0

	var body: some View {
		let menu = controller.viewState.actionMenu
		ActionMenuOverlay(
			menu: menu,
			focusToken: focusToken,
			onFilterChange: { text in
				controller.dispatch(.actionMenuQueryChanged(text: text))
			},
			onNavigate: { delta in
				controller.dispatch(.navigate(delta: delta))
			},
			onSelect: { index in
				controller.dispatch(.selectIndex(index: index))
			},
			onConfirm: {
				controller.dispatch(.confirm(nowSecs: LauncherController.nowSecs()))
			},
			onTriggerAction: { actionId in
				controller.dispatch(
					.triggerAction(actionId: actionId, nowSecs: LauncherController.nowSecs())
				)
			},
			onCancel: {
				controller.dispatch(.cancel)
			},
			onListHeightChange: onListHeightChange
		)
		.onAppear {
			if menu.open {
				focusToken += 1
			}
		}
		.onChange(of: menu.open) { _, isOpen in
			if isOpen {
				focusToken += 1
			}
		}
	}
}

/// Floating keyboard-driven context action menu (`Cmd+K`) rendered strictly
/// from `ActionMenuView` emitted by `ashley-core`.
struct ActionMenuOverlay: View {
	let menu: ActionMenuView
	let focusToken: Int
	let onFilterChange: (String) -> Void
	let onNavigate: (Int32) -> Void
	let onSelect: (UInt32) -> Void
	let onConfirm: () -> Void
	let onTriggerAction: (String) -> Void
	let onCancel: () -> Void
	let onListHeightChange: (CGFloat, ActionMenuLayoutKey) -> Void

	@State private var hoveredItemID: String?

	private struct MeasuredHeight: Equatable, Sendable {
		let height: CGFloat
		let key: ActionMenuLayoutKey
	}

	private var layoutKey: ActionMenuLayoutKey {
		ActionMenuLayoutKey(menu: menu)
	}

	var body: some View {
		let currentLayoutKey = layoutKey
		VStack(spacing: 0) {
			if menu.items.isEmpty {
				Text("No matching actions")
					.font(.system(size: 12))
					.foregroundStyle(PanelPalette.secondaryText)
					.padding(.vertical, 18)
					.frame(maxWidth: .infinity)
					.onGeometryChange(for: MeasuredHeight.self) { proxy in
						MeasuredHeight(height: ceil(proxy.size.height), key: currentLayoutKey)
					} action: { measured in
						onListHeightChange(measured.height, measured.key)
					}
			} else {
				ScrollView(.vertical) {
					VStack(spacing: 2) {
						ForEach(Array(menu.items.enumerated()), id: \.element.id) { index, item in
							let isSelected = menu.selectedIndex == UInt32(index)
							let itemID = item.id
							let isHovered = hoveredItemID == itemID
							HStack(spacing: 8) {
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
									hoveredItemID = itemID
								} else if hoveredItemID == itemID {
									hoveredItemID = nil
								}
							}
							.onTapGesture {
								onSelect(UInt32(index))
								onTriggerAction(itemID)
							}
						}
					}
					.padding(6)
					.onGeometryChange(for: MeasuredHeight.self) { proxy in
						MeasuredHeight(height: ceil(proxy.size.height), key: currentLayoutKey)
					} action: { measured in
						onListHeightChange(measured.height, measured.key)
					}
				}
				.scrollBounceBehavior(.basedOnSize)
				.frame(maxHeight: .infinity)
			}

			Rectangle()
				.fill(PanelPalette.divider)
				.frame(height: 1)

			HStack(spacing: 6) {
				Image(systemName: "magnifyingglass")
					.font(.system(size: 11))
					.foregroundStyle(PanelPalette.icon)
				SearchField(
					text: menu.filterQuery,
					placeholder: "Search actions…",
					fontSize: 12.5,
					focusToken: focusToken,
					onTextChange: onFilterChange,
					onNavigate: onNavigate,
					onConfirm: onConfirm,
					onCancel: onCancel,
					onBackspaceOnEmpty: {}
				)
			}
			.padding(.horizontal, 10)
			.frame(height: ActionMenuPanel.filterBarHeight)
		}
		.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
		.background(PanelPalette.backdropFill)
		.onChange(of: currentLayoutKey) { _, _ in
			if let hoveredItemID, !menu.items.contains(where: { $0.id == hoveredItemID }) {
				self.hoveredItemID = nil
			}
		}
	}
}
