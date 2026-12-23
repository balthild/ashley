import AppKit
import AshleyBridge
import SwiftUI

/// Translucent-black neutral color tokens shared across the main launcher panel.
///
/// Explicit alpha-blended black avoids macOS vibrant gray compositing, which
/// otherwise washes out over the panel's translucent white backdrop.
enum PanelPalette {
	static let placeholderNSColor = NSColor.black.withAlphaComponent(0.38)
	static let primaryText = Color.black.opacity(0.88)
	static let secondaryText = Color.black.opacity(0.58)
	static let tertiaryText = Color.black.opacity(0.42)
	static let icon = Color.black.opacity(0.52)
	static let chipFill = Color.black.opacity(0.08)
	static let badgeFill = Color.black.opacity(0.05)
	static let badgeFillSelected = Color.black.opacity(0.09)
	static let hoverFill = Color.black.opacity(0.06)
	static let selectionFill = Color.black.opacity(0.11)
	static let divider = Color.black.opacity(0.10)
	static let overlayBorder = Color.black.opacity(0.14)
}

/// Root launcher view rendered inside `LauncherPanel`.
///
/// Strictly renders `controller.viewState` without duplicating ranking,
/// prefix parsing, or action logic.
struct ContentView: View {
	let controller: LauncherController
	@State private var searchFocusToken = 0
	@State private var actionMenuFocusToken = 0

	var body: some View {
		let view = controller.viewState

		ZStack(alignment: .bottomTrailing) {
			VStack(spacing: 0) {
				searchBar(view: view)

				if view.windowTier == .expanded {
					Rectangle()
						.fill(PanelPalette.divider)
						.frame(height: 1)

					mainContent(view: view)
						.frame(maxWidth: .infinity, maxHeight: .infinity)

					Rectangle()
						.fill(PanelPalette.divider)
						.frame(height: 1)

					footerBar(view: view)
				}
			}
			.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)

			if view.actionMenu.open {
				Color.black.opacity(0.001)
					.contentShape(Rectangle())
					.onTapGesture {
						controller.dispatch(.cancel)
					}

				ActionMenuOverlay(
					menu: view.actionMenu,
					focusToken: actionMenuFocusToken,
					onFilterChange: { text in
						controller.dispatch(.actionMenuQueryChanged(text: text))
					},
					onMoveSelection: { delta in
						controller.dispatch(.moveSelection(delta: delta))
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
					onHeightChange: { height, key in
						controller.reportActionMenuHeight(height, key: key)
					}
				)
				.padding(.trailing, 10)
				.padding(.bottom, LauncherPanel.actionMenuBottomPadding)
			}
		}
		.background(Color.white.opacity(0.25))
		.onChange(of: view.visible) { _, isVisible in
			if isVisible {
				searchFocusToken += 1
			}
		}
		.onChange(of: view.actionMenu.open) { _, isOpen in
			if isOpen {
				actionMenuFocusToken += 1
			} else {
				searchFocusToken += 1
			}
		}
	}

	private func searchBar(view: ViewState) -> some View {
		HStack(spacing: 10) {
			Image(systemName: leadingIconName(for: view.mode))
				.font(.system(size: 17, weight: .medium))
				.foregroundStyle(PanelPalette.icon)

			if let pill = view.modePill {
				Text(pill)
					.font(.system(size: 12, weight: .semibold))
					.foregroundStyle(.white)
					.padding(.horizontal, 8)
					.padding(.vertical, 3)
					.background(Color.accentColor, in: Capsule())
			}

			SearchField(
				text: view.query,
				placeholder: view.placeholder,
				fontSize: max(16, CGFloat(controller.config.fontSize) + 3),
				focusToken: searchFocusToken,
				onTextChange: { text in
					controller.dispatch(
						.queryChanged(text: text, nowSecs: LauncherController.nowSecs())
					)
				},
				onMoveSelection: { delta in
					controller.dispatch(.moveSelection(delta: delta))
				},
				onConfirm: {
					controller.dispatch(.confirm(nowSecs: LauncherController.nowSecs()))
				},
				onCancel: {
					controller.dispatch(.cancel)
				},
				onBackspaceOnEmpty: {
					controller.dispatch(.backspaceOnEmpty)
				}
			)
			.frame(maxWidth: .infinity)

			if view.windowTier == .compact {
				Text("v\(AshleyVersion.string)")
					.font(.system(size: 11, design: .monospaced))
					.foregroundStyle(PanelPalette.tertiaryText)
			}
		}
		.padding(.horizontal, 16)
		.frame(height: LauncherPanel.searchBarHeight)
	}

	@ViewBuilder
	private func mainContent(view: ViewState) -> some View {
		if let detailPane = view.detailPane {
			HStack(spacing: 0) {
				resultColumn(view: view)
					.frame(width: 310)

				Rectangle()
					.fill(PanelPalette.divider)
					.frame(width: 1)

				DetailPaneView(pane: detailPane, fontSize: CGFloat(controller.config.fontSize))
					.frame(maxWidth: .infinity, maxHeight: .infinity)
			}
		} else {
			resultColumn(view: view)
		}
	}

	@ViewBuilder
	private func resultColumn(view: ViewState) -> some View {
		if view.results.isEmpty {
			VStack(spacing: 10) {
				Text(view.query.isEmpty ? "Start typing to search" : "No Matching Results")
					.font(.system(size: 14, weight: .medium))
					.foregroundStyle(PanelPalette.secondaryText)

				if view.query.isEmpty && view.mode == .default {
					HStack(spacing: 12) {
						modeTip(prefix: controller.config.fileModePrefix, label: "Files")
						modeTip(prefix: controller.config.dictionaryModePrefix, label: "Dictionary")
						modeTip(prefix: "⌘,", label: "Settings")
					}
				}
			}
			.frame(maxWidth: .infinity, maxHeight: .infinity)
		} else {
			ResultListView(
				rows: view.results,
				selectedIndex: view.selectedIndex,
				config: controller.config,
				onSelect: { index in
					controller.dispatch(.selectIndex(index: index))
				},
				onConfirm: {
					controller.dispatch(.confirm(nowSecs: LauncherController.nowSecs()))
				},
				onContentHeightChange: { height, key in
					controller.reportListContentHeight(height, key: key)
				}
			)
		}
	}

	private func footerBar(view: ViewState) -> some View {
		HStack(spacing: 12) {
			if !controller.accessibilityTrusted {
				Button {
					controller.requestAccessibilityPermission()
				} label: {
					Label("Enable Accessibility for Window Switching", systemImage: "lock.shield")
						.font(.system(size: 11, weight: .medium))
				}
				.buttonStyle(.plain)
				.foregroundStyle(.orange)
			} else if let status = view.statusMessage {
				Text(status)
					.font(.system(size: 11))
					.foregroundStyle(PanelPalette.secondaryText)
					.lineLimit(1)
			}

			Spacer()

			ForEach(Array(view.footerHints.enumerated()), id: \.offset) { _, hint in
				HStack(spacing: 4) {
					Text(hint.label)
						.font(.system(size: 11))
						.foregroundStyle(PanelPalette.secondaryText)
					Text(hint.key)
						.font(.system(size: 10, weight: .medium, design: .monospaced))
						.foregroundStyle(.primary)
						.padding(.horizontal, 5)
						.padding(.vertical, 2)
						.background(
							PanelPalette.chipFill,
							in: RoundedRectangle(cornerRadius: 4, style: .continuous)
						)
				}
			}
		}
		.padding(.horizontal, 14)
		.frame(height: LauncherPanel.footerBarHeight)
	}

	private func leadingIconName(for mode: ModeId) -> String {
		switch mode {
		case .default: return "magnifyingglass"
		case .fileSearch: return "doc.text.magnifyingglass"
		case .dictionary: return "book.closed"
		}
	}

	private func modeTip(prefix: String, label: String) -> some View {
		HStack(spacing: 4) {
			Text(prefix.trimmingCharacters(in: .whitespaces))
				.font(.system(size: 11, weight: .semibold, design: .monospaced))
				.foregroundStyle(.primary)
				.padding(.horizontal, 6)
				.padding(.vertical, 2)
				.background(
					PanelPalette.chipFill,
					in: RoundedRectangle(cornerRadius: 4, style: .continuous)
				)
			Text(label)
				.font(.system(size: 11.5))
				.foregroundStyle(PanelPalette.secondaryText)
		}
	}
}
