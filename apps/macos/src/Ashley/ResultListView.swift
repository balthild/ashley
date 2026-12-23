import AppKit
import AshleyBridge
import SwiftUI

/// Scrollable list of ranked `ResultRow` items with native icons, secondary
/// metadata, matched bilingual alias indicators, and UTF-8 highlight spans.
struct ResultListView: View {
	let rows: [ResultRow]
	let selectedIndex: UInt32?
	let config: Config
	let onSelect: (UInt32) -> Void
	let onConfirm: () -> Void

	private var baseFontSize: CGFloat {
		CGFloat(config.fontSize)
	}

	private var verticalPadding: CGFloat {
		let base = CGFloat(config.rowPadding)
		switch config.density {
		case .compact: return max(4, base - 2)
		case .comfortable: return base
		case .spacious: return base + 3
		}
	}

	private var iconSize: CGFloat {
		switch config.density {
		case .compact: return 22
		case .comfortable: return 28
		case .spacious: return 32
		}
	}

	var body: some View {
		ScrollViewReader { proxy in
			ScrollView(.vertical) {
				LazyVStack(spacing: 2) {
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
				.padding(.vertical, 6)
			}
			.onChange(of: selectedIndex) { _, newValue in
				guard let idx = newValue.map(Int.init), rows.indices.contains(idx) else { return }
				withAnimation(.easeOut(duration: 0.08)) {
					proxy.scrollTo(rows[idx].id, anchor: .center)
				}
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
							.foregroundStyle(.secondary)
							.padding(.horizontal, 5)
							.padding(.vertical, 1)
							.background(.quaternary, in: Capsule())
							.lineLimit(1)
					}
				}

				if let subtitle = row.subtitle, !subtitle.isEmpty {
					Text(subtitle)
						.font(.system(size: max(10, fontSize - 2.5)))
						.foregroundStyle(.secondary)
						.lineLimit(1)
						.truncationMode(.middle)
				}
			}

			Spacer(minLength: 8)

			Text(row.badge)
				.font(.system(size: 11, weight: .medium))
				.foregroundStyle(isSelected ? .primary : .secondary)
				.padding(.horizontal, 7)
				.padding(.vertical, 2)
				.background(
					Capsule()
						.fill(isSelected ? Color.primary.opacity(0.10) : Color.primary.opacity(0.05))
				)
		}
		.padding(.horizontal, 10)
		.padding(.vertical, verticalPadding)
		.background(
			RoundedRectangle(cornerRadius: 8, style: .continuous)
				.fill(isSelected ? Color.accentColor.opacity(0.22) : Color.clear)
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
