import AshleyBridge
import SwiftUI

/// Layout key identifying the items rendered inside `ActionMenuOverlay`.
struct ActionMenuLayoutKey: Equatable, Sendable {
	let itemIDs: [String]

	init(menu: ActionMenuView) {
		self.itemIDs = menu.items.map(\.id)
	}
}

/// Floating keyboard-driven context action menu (`Cmd+K`) rendered strictly
/// from `ActionMenuView` emitted by `ashley-core`.
struct ActionMenuOverlay: View {
	let menu: ActionMenuView
	let focusToken: Int
	let onFilterChange: (String) -> Void
	let onMoveSelection: (Int32) -> Void
	let onSelect: (UInt32) -> Void
	let onConfirm: () -> Void
	let onTriggerAction: (String) -> Void
	let onCancel: () -> Void
	let onHeightChange: (CGFloat, ActionMenuLayoutKey) -> Void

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
				}
				.frame(maxHeight: 200)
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
					onMoveSelection: onMoveSelection,
					onConfirm: onConfirm,
					onCancel: onCancel,
					onBackspaceOnEmpty: {}
				)
			}
			.padding(.horizontal, 10)
			.frame(height: 32)
		}
		.frame(width: 260)
		.background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
		.overlay(
			RoundedRectangle(cornerRadius: 10, style: .continuous)
				.strokeBorder(PanelPalette.overlayBorder, lineWidth: 1)
		)
		.shadow(color: .black.opacity(0.28), radius: 14, y: 6)
		.onGeometryChange(for: MeasuredHeight.self) { proxy in
			MeasuredHeight(height: ceil(proxy.size.height), key: currentLayoutKey)
		} action: { measured in
			onHeightChange(measured.height, measured.key)
		}
	}
}
