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

		VStack(spacing: 0) {
			searchBar(view: view)

			if view.windowTier == .expanded {
				Divider()
					.opacity(0.45)

				mainContent(view: view)
					.frame(maxWidth: .infinity, maxHeight: .infinity)

				Divider()
					.opacity(0.45)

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
	}

	private func searchBar(view: ViewState) -> some View {
		HStack(spacing: 10) {
			Image(systemName: leadingIconName(for: view.mode))
				.font(.system(size: 17, weight: .medium))
				.foregroundStyle(.secondary)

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
					.foregroundStyle(.tertiary)
			}
		}
		.padding(.horizontal, 16)
		.frame(height: 60)
	}

	@ViewBuilder
	private func mainContent(view: ViewState) -> some View {
		if view.results.isEmpty {
			VStack(spacing: 6) {
				Text(view.query.isEmpty ? "Start typing to search" : "No Matching Results")
					.font(.system(size: 14, weight: .medium))
					.foregroundStyle(.secondary)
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
					.foregroundStyle(.secondary)
					.lineLimit(1)
			}

			Spacer()

			ForEach(Array(view.footerHints.enumerated()), id: \.offset) { _, hint in
				HStack(spacing: 4) {
					Text(hint.label)
						.font(.system(size: 11))
						.foregroundStyle(.secondary)
					Text(hint.key)
						.font(.system(size: 10, weight: .medium, design: .monospaced))
						.foregroundStyle(.primary)
						.padding(.horizontal, 5)
						.padding(.vertical, 2)
						.background(.quaternary, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
				}
			}
		}
		.padding(.horizontal, 14)
		.frame(height: 32)
	}

	private func leadingIconName(for mode: ModeId) -> String {
		switch mode {
		case .default: return "magnifyingglass"
		case .fileSearch: return "doc.text.magnifyingglass"
		case .dictionary: return "book.closed"
		}
	}
}
