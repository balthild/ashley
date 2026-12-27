import AshleyBridge
import SwiftUI

/// Root launcher view rendered inside `LauncherPanel`.
///
/// Strictly renders `controller.viewState` without duplicating ranking,
/// prefix parsing, or action logic.
struct ContentView: View {
	let controller: LauncherController
	@State private var searchFocusToken = 0

	var body: some View {
		let view = controller.viewState
		let showExpandedContent = view.visible && view.windowTier == .expanded

		VStack(spacing: 0) {
			VStack(spacing: 0) {
				searchBar(view: view)

				if showExpandedContent {
					Rectangle()
						.fill(PanelPalette.divider)
						.frame(height: 1)

					mainContent(view: view)
						.frame(maxWidth: .infinity, maxHeight: .infinity)
				}
			}
			.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
			.background(PanelPalette.backdropFill)

			if showExpandedContent {
				footerBar(view: view)
			}
		}
		.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
		.onChange(of: view.visible) { _, isVisible in
			if isVisible {
				searchFocusToken += 1
			}
		}
		.onChange(of: view.actionMenu.open) { _, isOpen in
			if !isOpen {
				searchFocusToken += 1
			}
		}
		.onChange(of: controller.footerMenuOpen) { _, isOpen in
			if !isOpen {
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
					.background(PanelPalette.modePillFill, in: Capsule())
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
				onNavigate: { delta in
					controller.dispatch(.navigate(delta: delta))
				},
				onConfirm: {
					controller.dispatch(.confirm(nowSecs: LauncherController.nowSecs()))
				},
				onCancel: {
					controller.dispatch(.cancel)
				},
				onBackspaceOnEmpty: {
					controller.dispatch(.backspaceOnEmpty)
				},
				onTab: {
					controller.dispatch(.completeSelection(nowSecs: LauncherController.nowSecs()))
					return true
				}
			)
			.frame(maxWidth: .infinity)
		}
		.padding(.horizontal, 16)
		.frame(height: LauncherPanel.searchBarHeight)
	}

	@ViewBuilder
	private func mainContent(view: ViewState) -> some View {
		if let detailPane = view.detailPane {
			let listWidth = round(CGFloat(controller.config.panelWidth) * 0.42)
			HStack(spacing: 0) {
				resultColumn(view: view)
					.frame(width: listWidth)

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
						modeTip(prefix: controller.config.windowModePrefix, label: "Windows")
						modeTip(prefix: controller.config.fileModePrefix, label: "Files")
						modeTip(prefix: controller.config.dictionaryModePrefix, label: "Dictionary")
						modeTip(prefix: controller.config.ejectModePrefix, label: "Eject")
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
		VStack(spacing: 0) {
			// Composite the footer separator over `footerFill` rather than `backdropFill`
			// so its perceived darkness matches the search-bar divider against the brighter bar.
			Rectangle()
				.fill(PanelPalette.divider)
				.frame(height: 1)

			HStack(spacing: 8) {
				FooterAppMenuButton(
					isPanelVisible: view.visible,
					isActive: controller.footerMenuOpen,
					onActivate: {
						controller.toggleFooterMenu()
					}
				)

				if !controller.accessibilityTrusted {
					Button {
						controller.requestAccessibilityPermission()
					} label: {
						Label("Enable Accessibility for Window Switching", systemImage: "lock.shield")
							.font(.system(size: 11, weight: .medium))
							.lineLimit(1)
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

				HStack(spacing: 4) {
					ForEach(Array(view.footerHints.enumerated()), id: \.element.action) { _, hint in
						FooterHintButton(
							hint: hint,
							isPanelVisible: view.visible,
							onActivate: {
								controller.activateFooterAction(hint.action)
							}
						)
					}
				}
			}
			.padding(.horizontal, 6)
			.frame(height: LauncherPanel.footerBarHeight)
		}
		.background(PanelPalette.footerFill)
	}

	private func leadingIconName(for mode: ModeId) -> String {
		switch mode {
		case .default: return "magnifyingglass"
		case .windows: return "macwindow.on.rectangle"
		case .fileSearch: return "doc.text.magnifyingglass"
		case .dictionary: return "book.closed"
		case .eject: return "eject"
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
					PanelPalette.keycapFill,
					in: RoundedRectangle(cornerRadius: 4, style: .continuous)
				)
			Text(label)
				.font(.system(size: 11.5))
				.foregroundStyle(PanelPalette.secondaryText)
		}
	}
}

private struct FooterAppMenuButton: View {
	let isPanelVisible: Bool
	let isActive: Bool
	let onActivate: () -> Void

	@State private var isHovered = false

	var body: some View {
		Button(action: onActivate) {
			Image(systemName: "ellipsis")
				.font(.system(size: 13, weight: .medium))
				.foregroundStyle(PanelPalette.icon)
				.frame(width: 16, height: 16)
		}
		.buttonStyle(FooterIconButtonStyle(isHovered: isHovered, isActive: isActive))
		.accessibilityLabel("Ashley Menu")
		.onHover { hovering in
			isHovered = hovering
		}
		.onChange(of: isPanelVisible) { _, visible in
			if !visible {
				isHovered = false
			}
		}
	}
}

private struct FooterIconButtonStyle: ButtonStyle {
	let isHovered: Bool
	let isActive: Bool

	func makeBody(configuration: Configuration) -> some View {
		let fill: Color =
			if configuration.isPressed || isActive {
				PanelPalette.pressedFill
			} else if isHovered {
				PanelPalette.hoverFill
			} else {
				.clear
			}

		configuration.label
			.padding(4)
			.background(
				RoundedRectangle(cornerRadius: 6, style: .continuous)
					.fill(fill)
			)
			.contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
	}
}

private struct FooterHintButton: View {
	let hint: FooterHint
	let isPanelVisible: Bool
	let onActivate: () -> Void
	@State private var isHovered = false

	var body: some View {
		Button(action: onActivate) {
			HStack(spacing: 4) {
				Text(hint.label)
					.font(.system(size: 11))
					.foregroundStyle(PanelPalette.secondaryText)
					.lineLimit(1)
				Text(hint.key)
					.font(.system(size: 10, weight: .medium, design: .monospaced))
					.foregroundStyle(.primary)
					.lineLimit(1)
					.padding(.horizontal, 5)
					.padding(.vertical, 2)
					.background(
						PanelPalette.keycapFill,
						in: RoundedRectangle(cornerRadius: 4, style: .continuous)
					)
			}
			.fixedSize(horizontal: true, vertical: false)
		}
		.buttonStyle(FooterHintButtonStyle(isHovered: isHovered, isActive: hint.active))
		.onHover { hovering in
			isHovered = hovering
		}
		.onChange(of: isPanelVisible) { _, visible in
			if !visible {
				isHovered = false
			}
		}
	}
}

private struct FooterHintButtonStyle: ButtonStyle {
	let isHovered: Bool
	let isActive: Bool

	func makeBody(configuration: Configuration) -> some View {
		let fill: Color =
			if configuration.isPressed || isActive {
				PanelPalette.pressedFill
			} else if isHovered {
				PanelPalette.hoverFill
			} else {
				.clear
			}

		configuration.label
			.padding(.horizontal, 6)
			.padding(.vertical, 4)
			.background(
				RoundedRectangle(cornerRadius: 6, style: .continuous)
					.fill(fill)
			)
			.contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
	}
}
