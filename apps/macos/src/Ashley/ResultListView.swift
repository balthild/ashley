import AppKit
import AshleyBridge
import SwiftUI

/// Layout key identifying the set of rows and typography metrics currently
/// rendered by `ResultListView` so cached height measurements stay aligned
/// with the active result set without resetting on selection moves.
struct ListLayoutKey: Equatable, Sendable {
	let rowIDs: [String]
	let density: UiDensity
	let fontSize: UInt32
	let rowPadding: UInt32

	init(rows: [ResultRow], config: Config) {
		self.rowIDs = rows.map(\.id)
		self.density = config.density
		self.fontSize = config.fontSize
		self.rowPadding = config.rowPadding
	}
}

/// Shared row geometry metrics used by both `ResultListView` rendering and
/// `LauncherPanel` height estimation.
enum ResultListMetrics {
	static let rowSpacing: CGFloat = 2
	static let listVerticalPadding: CGFloat = 6

	static func verticalPadding(for config: Config) -> CGFloat {
		let base = CGFloat(config.rowPadding)
		switch config.density {
		case .compact: return max(4, base - 2)
		case .comfortable: return base
		case .spacious: return base + 3
		}
	}

	static func iconSize(for config: Config) -> CGFloat {
		switch config.density {
		case .compact: return 22
		case .comfortable: return 28
		case .spacious: return 32
		}
	}

	/// Estimates total `ResultListView` content height using AppKit font metrics
	/// so `LauncherPanel` can size accurately before SwiftUI finishes layout.
	static func estimatedHeight(for rows: [ResultRow], config: Config) -> CGFloat {
		guard !rows.isEmpty else { return 0 }
		let fontSize = CGFloat(config.fontSize)
		let titleLineHeight = singleLineHeight(forSize: fontSize)
		let subtitleLineHeight = singleLineHeight(forSize: max(10, fontSize - 2.5))
		let icon = iconSize(for: config)
		let pad = verticalPadding(for: config)

		var total = listVerticalPadding * 2
		for (index, row) in rows.enumerated() {
			let hasSubtitle = row.subtitle.map { !$0.isEmpty } ?? false
			let textHeight =
				hasSubtitle ? (titleLineHeight + 2 + subtitleLineHeight) : titleLineHeight
			total += max(icon, textHeight) + (pad * 2)
			if index > 0 {
				total += rowSpacing
			}
		}
		return ceil(total)
	}

	private static func singleLineHeight(forSize size: CGFloat) -> CGFloat {
		let font = NSFont.systemFont(ofSize: size, weight: .regular)
		return ceil(font.ascender - font.descender + font.leading)
	}
}

/// Scrollable list of ranked `ResultRow` items with native icons, secondary
/// metadata, matched bilingual alias indicators, and UTF-8 highlight spans.
struct ResultListView: View {
	let rows: [ResultRow]
	let selectedIndex: UInt32?
	let config: Config
	let onSelect: (UInt32) -> Void
	let onConfirm: () -> Void
	let onContentHeightChange: (CGFloat, ListLayoutKey) -> Void

	private var baseFontSize: CGFloat {
		CGFloat(config.fontSize)
	}

	private var verticalPadding: CGFloat {
		ResultListMetrics.verticalPadding(for: config)
	}

	private var iconSize: CGFloat {
		ResultListMetrics.iconSize(for: config)
	}

	private struct MeasuredHeight: Equatable, Sendable {
		let height: CGFloat
		let key: ListLayoutKey
	}

	private var layoutKey: ListLayoutKey {
		ListLayoutKey(rows: rows, config: config)
	}

	var body: some View {
		let currentLayoutKey = layoutKey
		ScrollViewReader { proxy in
			ScrollView(.vertical) {
				LazyVStack(spacing: ResultListMetrics.rowSpacing) {
					ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
						let isSelected = selectedIndex == UInt32(index)
						ResultRowCell(
							row: row,
							isSelected: isSelected,
							fontSize: baseFontSize,
							verticalPadding: verticalPadding,
							iconSize: iconSize
						)
						.id(row.id)
						.contentShape(Rectangle())
						.onTapGesture(count: 2) {
							onSelect(UInt32(index))
							onConfirm()
						}
						.onTapGesture(count: 1) {
							onSelect(UInt32(index))
						}
					}
				}
				.padding(.horizontal, 8)
				.padding(.vertical, ResultListMetrics.listVerticalPadding)
				.onGeometryChange(for: MeasuredHeight.self) { proxy in
					MeasuredHeight(height: ceil(proxy.size.height), key: currentLayoutKey)
				} action: { measured in
					onContentHeightChange(measured.height, measured.key)
				}
			}
			.scrollBounceBehavior(.basedOnSize)
			.onChange(of: selectedIndex) { _, newValue in
				guard let idx = newValue.map(Int.init), rows.indices.contains(idx) else { return }
				withAnimation(.easeOut(duration: 0.08)) {
					proxy.scrollTo(rows[idx].id)
				}
			}
			.onChange(of: rows.first?.id) { _, firstID in
				guard selectedIndex == 0, let firstID else { return }
				proxy.scrollTo(firstID, anchor: .top)
			}
		}
	}
}

private struct ResultRowCell: View {
	let row: ResultRow
	let isSelected: Bool
	let fontSize: CGFloat
	let verticalPadding: CGFloat
	let iconSize: CGFloat

	var body: some View {
		HStack(spacing: 10) {
			Image(nsImage: IconCache.shared.icon(forKey: row.iconKey))
				.resizable()
				.interpolation(.high)
				.aspectRatio(contentMode: .fit)
				.frame(width: iconSize, height: iconSize)

			VStack(alignment: .leading, spacing: 2) {
				HStack(spacing: 6) {
					Text(highlightedTitle(row.title, spans: row.highlights, fontSize: fontSize))
						.lineLimit(1)
						.truncationMode(.tail)

					if let alias = row.matchedAlias, !alias.isEmpty {
						Text(alias)
							.font(.system(size: max(10, fontSize - 3), weight: .medium))
							.foregroundStyle(PanelPalette.secondaryText)
							.padding(.horizontal, 5)
							.padding(.vertical, 1)
							.background(PanelPalette.chipFill, in: Capsule())
							.lineLimit(1)
					}
				}

				if let subtitle = row.subtitle, !subtitle.isEmpty {
					Text(subtitle)
						.font(.system(size: max(10, fontSize - 2.5)))
						.foregroundStyle(PanelPalette.secondaryText)
						.lineLimit(1)
						.truncationMode(.middle)
				}
			}

			Spacer(minLength: 8)

			Text(row.badge)
				.font(.system(size: 11, weight: .medium))
				.foregroundStyle(isSelected ? Color.primary : PanelPalette.secondaryText)
				.padding(.horizontal, 7)
				.padding(.vertical, 2)
				.background(
					Capsule()
						.fill(isSelected ? PanelPalette.badgeFillSelected : PanelPalette.badgeFill)
				)
		}
		.padding(.horizontal, 10)
		.padding(.vertical, verticalPadding)
		.background(
			RoundedRectangle(cornerRadius: 8, style: .continuous)
				.fill(isSelected ? PanelPalette.selectionFill : Color.clear)
		)
	}
}

/// Converts UTF-8 byte `HighlightSpan`s from Rust into a styled `AttributedString`.
private func highlightedTitle(
	_ title: String,
	spans: [HighlightSpan],
	fontSize: CGFloat
) -> AttributedString {
	var attributed = AttributedString(title)
	attributed.font = .system(size: fontSize, weight: .regular)
	attributed.foregroundColor = .primary

	let utf8 = title.utf8
	for span in spans {
		let startOffset = Int(span.start)
		let endOffset = Int(span.end)
		guard startOffset >= 0, endOffset > startOffset, endOffset <= utf8.count else {
			continue
		}
		let utf8Start = utf8.index(utf8.startIndex, offsetBy: startOffset)
		let utf8End = utf8.index(utf8.startIndex, offsetBy: endOffset)
		guard let strStart = String.Index(utf8Start, within: title),
			let strEnd = String.Index(utf8End, within: title),
			let attrStart = AttributedString.Index(strStart, within: attributed),
			let attrEnd = AttributedString.Index(strEnd, within: attributed)
		else {
			continue
		}
		attributed[attrStart..<attrEnd].font = .system(size: fontSize, weight: .semibold)
		attributed[attrStart..<attrEnd].foregroundColor = .accentColor
	}

	return attributed
}
