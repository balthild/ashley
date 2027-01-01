import AppKit
import AshleyBridge
import SwiftUI

/// Layout key identifying the rows and height-affecting typography metrics
/// currently rendered by `ResultListView` so cached height measurements stay
/// aligned with the active result set without resetting on selection moves.
struct ListLayoutKey: Equatable, Sendable {
	struct RowSignature: Equatable, Sendable {
		let id: String
		let hasSectionHeader: Bool
		let hasSubtitle: Bool
		let hasIcon: Bool

		init(row: ResultRow) {
			self.id = row.id
			self.hasSectionHeader = row.sectionHeader.map { !$0.isEmpty } ?? false
			self.hasSubtitle = row.subtitle.map { !$0.isEmpty } ?? false
			self.hasIcon = row.iconKey.map { !$0.isEmpty } ?? false
		}

		func matches(_ row: ResultRow) -> Bool {
			id == row.id
				&& hasSectionHeader == (row.sectionHeader.map { !$0.isEmpty } ?? false)
				&& hasSubtitle == (row.subtitle.map { !$0.isEmpty } ?? false)
				&& hasIcon == (row.iconKey.map { !$0.isEmpty } ?? false)
		}
	}

	let rows: [RowSignature]
	let density: UiDensity
	let fontSize: UInt32
	let rowPadding: UInt32

	init(rows: [ResultRow], config: Config) {
		self.rows = rows.map(RowSignature.init)
		self.density = config.density
		self.fontSize = config.fontSize
		self.rowPadding = config.rowPadding
	}

	/// Compares against `rows` and `config` without allocating a temporary array.
	func matches(rows: [ResultRow], config: Config) -> Bool {
		guard density == config.density,
			fontSize == config.fontSize,
			rowPadding == config.rowPadding,
			self.rows.count == rows.count
		else {
			return false
		}
		for index in self.rows.indices where !self.rows[index].matches(rows[index]) {
			return false
		}
		return true
	}
}

/// Shared row geometry metrics used by both `ResultListView` rendering and
/// `LauncherPanel` height estimation.
@MainActor
enum ResultListMetrics {
	static let rowSpacing: CGFloat = 2
	static let listVerticalPadding: CGFloat = 6
	static let sectionHeaderFontSize: CGFloat = 11
	static let sectionHeaderBottomPadding: CGFloat = 3
	/// Maximum row count laid out eagerly in a `VStack` so content-adaptive panels
	/// measure exact height in a single pass without `LazyVStack` estimate jitter.
	/// Covers every list short enough to fit below `LauncherPanel`'s height ceiling.
	static let eagerLayoutRowLimit = 16
	private static let referenceFontSize: CGFloat = 14
	private static var lineHeightCache: [CGFloat: CGFloat] = [:]
	private static var semiboldLineHeightCache: [CGFloat: CGFloat] = [:]

	static func sectionHeaderTopPadding(isFirstRow: Bool) -> CGFloat {
		isFirstRow ? 2 : 8
	}

	static func sectionHeaderHeight(isFirstRow: Bool) -> CGFloat {
		semiboldLineHeight(forSize: sectionHeaderFontSize)
			+ sectionHeaderTopPadding(isFirstRow: isFirstRow)
			+ sectionHeaderBottomPadding
	}

	static func verticalPadding(for config: Config) -> CGFloat {
		let base = CGFloat(config.rowPadding)
		switch config.density {
		case .compact: return max(4, base - 2)
		case .comfortable: return base
		case .spacious: return base + 3
		}
	}

	static func iconVerticalPadding(for config: Config) -> CGFloat {
		max(2, round(verticalPadding(for: config) * 0.5))
	}

	static func iconSize(for config: Config) -> CGFloat {
		let baseSize: CGFloat =
			switch config.density {
			case .compact: 26
			case .comfortable: 34
			case .spacious: 38
			}
		let scale = CGFloat(config.fontSize) / referenceFontSize
		return max(16, round(baseSize * scale))
	}

	/// Returns the minimum possible height of `rowCount` rows under `config`
	/// (assuming no subtitles or icons) in `O(1)` time without scanning `rows`.
	static func minimumPossibleHeight(rowCount: Int, config: Config) -> CGFloat {
		guard rowCount > 0 else { return 0 }
		let fontSize = CGFloat(config.fontSize)
		let minRowHeight =
			singleLineHeight(forSize: fontSize) + (verticalPadding(for: config) * 2)
		return ceil(
			(listVerticalPadding * 2)
				+ (CGFloat(rowCount) * minRowHeight)
				+ (CGFloat(rowCount - 1) * rowSpacing)
		)
	}

	/// Estimates total `ResultListView` content height using AppKit font metrics
	/// so `LauncherPanel` can size accurately before SwiftUI finishes layout.
	static func estimatedHeight(for rows: [ResultRow], config: Config) -> CGFloat {
		guard !rows.isEmpty else { return 0 }
		let metrics = rowFontMetrics(for: config)

		var total = listVerticalPadding * 2
		for (index, row) in rows.enumerated() {
			if row.sectionHeader.map({ !$0.isEmpty }) ?? false {
				total += sectionHeaderHeight(isFirstRow: index == 0)
			}
			total += estimatedRowHeight(for: row, metrics: metrics)
			if index > 0 {
				total += rowSpacing
			}
		}
		return ceil(total)
	}

	/// Estimates the vertical range of the row at `targetIndex` inside the scroll
	/// content coordinate space (`y = 0` at the top of `listVerticalPadding`).
	///
	/// Includes the row's section header in `minY` so scrolling upward onto the
	/// first item of a desktop group also reveals its group heading.
	static func estimatedRowRange(
		at targetIndex: Int,
		in rows: [ResultRow],
		config: Config
	) -> (minY: CGFloat, maxY: CGFloat)? {
		guard rows.indices.contains(targetIndex) else { return nil }
		let metrics = rowFontMetrics(for: config)

		var y = listVerticalPadding
		for index in 0...targetIndex {
			let headerHeight: CGFloat =
				(rows[index].sectionHeader.map { !$0.isEmpty } ?? false)
				? sectionHeaderHeight(isFirstRow: index == 0)
				: 0
			let rowHeight = estimatedRowHeight(for: rows[index], metrics: metrics)
			if index == targetIndex {
				return (minY: y, maxY: y + headerHeight + rowHeight)
			}
			y += headerHeight + rowHeight + rowSpacing
		}
		return nil
	}

	private struct RowFontMetrics {
		let titleLineHeight: CGFloat
		let subtitleLineHeight: CGFloat
		let iconSize: CGFloat
		let verticalPadding: CGFloat
		let iconVerticalPadding: CGFloat
	}

	private static func rowFontMetrics(for config: Config) -> RowFontMetrics {
		let fontSize = CGFloat(config.fontSize)
		return RowFontMetrics(
			titleLineHeight: singleLineHeight(forSize: fontSize),
			subtitleLineHeight: singleLineHeight(forSize: max(10, fontSize - 2.5)),
			iconSize: iconSize(for: config),
			verticalPadding: verticalPadding(for: config),
			iconVerticalPadding: iconVerticalPadding(for: config)
		)
	}

	private static func estimatedRowHeight(for row: ResultRow, metrics: RowFontMetrics) -> CGFloat {
		let hasSubtitle = row.subtitle.map { !$0.isEmpty } ?? false
		let hasIcon = row.iconKey.map { !$0.isEmpty } ?? false
		let textHeight =
			hasSubtitle
			? (metrics.titleLineHeight + 2 + metrics.subtitleLineHeight)
			: metrics.titleLineHeight
		let textColumnHeight = textHeight + (metrics.verticalPadding * 2)
		guard hasIcon else {
			return textColumnHeight
		}
		let iconColumnHeight = metrics.iconSize + (metrics.iconVerticalPadding * 2)
		return max(iconColumnHeight, textColumnHeight)
	}

	private static func singleLineHeight(forSize size: CGFloat) -> CGFloat {
		if let cached = lineHeightCache[size] {
			return cached
		}
		// Measure SwiftUI's actual single-line `Text` height instead of raw `NSFont`
		// metrics, which under-report by 1–2 pt at sizes such as default 15 pt.
		let probe = NSHostingView(
			rootView: Text("Ag")
				.font(.system(size: size, weight: .regular))
				.lineLimit(1)
		)
		let measured = ceil(probe.fittingSize.height)
		let height: CGFloat
		if measured > 0 {
			height = measured
		} else {
			let font = NSFont.systemFont(ofSize: size, weight: .regular)
			height = ceil(font.ascender - font.descender + font.leading)
		}
		lineHeightCache[size] = height
		return height
	}

	private static func semiboldLineHeight(forSize size: CGFloat) -> CGFloat {
		if let cached = semiboldLineHeightCache[size] {
			return cached
		}
		let probe = NSHostingView(
			rootView: Text("Ag")
				.font(.system(size: size, weight: .semibold))
				.lineLimit(1)
		)
		let measured = ceil(probe.fittingSize.height)
		let height: CGFloat
		if measured > 0 {
			height = measured
		} else {
			let font = NSFont.systemFont(ofSize: size, weight: .semibold)
			height = ceil(font.ascender - font.descender + font.leading)
		}
		semiboldLineHeightCache[size] = height
		return height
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

	@State private var scrollPosition = ScrollPosition()
	@State private var metricsBox = ScrollMetricsBox()
	@State private var hoveredRowID: String?

	private var baseFontSize: CGFloat {
		CGFloat(config.fontSize)
	}

	private var verticalPadding: CGFloat {
		ResultListMetrics.verticalPadding(for: config)
	}

	private var iconVerticalPadding: CGFloat {
		ResultListMetrics.iconVerticalPadding(for: config)
	}

	private var iconSize: CGFloat {
		ResultListMetrics.iconSize(for: config)
	}

	private struct MeasuredHeight: Equatable, Sendable {
		let height: CGFloat
		let key: ListLayoutKey
	}

	/// Non-`@Observable` reference box holding imperative scroll and click state
	/// so geometry and double-click writes never invalidate `ResultListView.body`.
	@MainActor
	private final class ScrollMetricsBox {
		var scrollGeometry = ScrollGeometry(
			contentOffset: .zero,
			contentSize: .zero,
			contentInsets: EdgeInsets(),
			containerSize: .zero
		)
		var lastClickedRowID: String?
		var lastClickUptime: TimeInterval = 0
	}

	var body: some View {
		let selectedRowID: String? = selectedIndex.flatMap { raw in
			let idx = Int(raw)
			return rows.indices.contains(idx) ? rows[idx].id : nil
		}

		ScrollView(.vertical) {
			// Use `VStack` for short lists so adaptive height measurements do not suffer
			// from `LazyVStack` estimate oscillation, keeping `LazyVStack` for long lists
			// (which already clamp to `LauncherPanel`'s height ceiling).
			if rows.count <= ResultListMetrics.eagerLayoutRowLimit {
				let currentLayoutKey = ListLayoutKey(rows: rows, config: config)
				VStack(spacing: ResultListMetrics.rowSpacing) {
					rowItems(selectedRowID: selectedRowID)
				}
				.padding(.horizontal, 8)
				.padding(.vertical, ResultListMetrics.listVerticalPadding)
				.onGeometryChange(for: MeasuredHeight.self) { proxy in
					MeasuredHeight(height: ceil(proxy.size.height), key: currentLayoutKey)
				} action: { measured in
					onContentHeightChange(measured.height, measured.key)
				}
			} else {
				LazyVStack(spacing: ResultListMetrics.rowSpacing) {
					rowItems(selectedRowID: selectedRowID)
				}
				.padding(.horizontal, 8)
				.padding(.vertical, ResultListMetrics.listVerticalPadding)
			}
		}
		.scrollPosition($scrollPosition)
		.scrollBounceBehavior(.basedOnSize)
		.background(WindowDragBlocker())
		.onScrollGeometryChange(for: ScrollGeometry.self, of: { $0 }) { _, newGeometry in
			metricsBox.scrollGeometry = newGeometry
		}
		.onChange(of: rows.count) { _, _ in
			pruneStaleHover()
		}
		.onChange(of: selectedIndex) { _, newValue in
			guard let idx = newValue.map(Int.init), rows.indices.contains(idx) else { return }
			scrollRowIntoView(at: idx)
		}
		.onChange(of: rows.first?.id) { _, firstID in
			pruneStaleHover()
			guard selectedIndex == 0, firstID != nil else { return }
			scrollPosition.scrollTo(edge: .top)
		}
	}

	@ViewBuilder
	private func rowItems(selectedRowID: String?) -> some View {
		ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
			let rowID = row.id
			let isSelected = rowID == selectedRowID
			VStack(alignment: .leading, spacing: 0) {
				if let header = row.sectionHeader, !header.isEmpty {
					ResultSectionHeaderView(title: header, isFirstRow: index == 0)
				}
				ResultRowCell(
					row: row,
					isSelected: isSelected,
					isHovered: hoveredRowID == rowID,
					fontSize: baseFontSize,
					verticalPadding: verticalPadding,
					iconVerticalPadding: iconVerticalPadding,
					iconSize: iconSize
				)
				.contentShape(Rectangle())
				.onHover { hovering in
					if hovering {
						hoveredRowID = rowID
					} else if hoveredRowID == rowID {
						hoveredRowID = nil
					}
				}
				.onTapGesture {
					// Handle double-click inside a single tap gesture instead of pairing
					// `.onTapGesture(count: 2)` with `count: 1`, which delays single-click
					// selection by the system double-click interval.
					handleRowClick(rowID: rowID, wasSelected: isSelected)
				}
			}
		}
	}

	private func pruneStaleHover() {
		guard let hoveredRowID else { return }
		if !rows.contains(where: { $0.id == hoveredRowID }) {
			self.hoveredRowID = nil
		}
	}

	private func handleRowClick(rowID: String, wasSelected: Bool) {
		guard let index = rows.firstIndex(where: { $0.id == rowID }) else { return }
		let now = ProcessInfo.processInfo.systemUptime
		let isDoubleClick =
			wasSelected
			&& metricsBox.lastClickedRowID == rowID
			&& (now - metricsBox.lastClickUptime) <= NSEvent.doubleClickInterval
		onSelect(UInt32(index))
		if isDoubleClick {
			metricsBox.lastClickedRowID = nil
			onConfirm()
		} else {
			metricsBox.lastClickedRowID = rowID
			metricsBox.lastClickUptime = now
		}
	}

	private func scrollRowIntoView(at index: Int) {
		let scrollGeometry = metricsBox.scrollGeometry
		let containerHeight = scrollGeometry.containerSize.height
		guard containerHeight > 0 else { return }
		guard
			let rowRange = ResultListMetrics.estimatedRowRange(
				at: index,
				in: rows,
				config: config
			)
		else {
			return
		}

		// Add the list's vertical padding as scroll breathing room so newly revealed
		// items never sit flush against the top or bottom scroll edges.
		let edgeMargin = ResultListMetrics.listVerticalPadding
		let viewportTop = scrollGeometry.visibleRect.minY
		let viewportBottom = scrollGeometry.visibleRect.maxY
		let maxOffset = max(0, scrollGeometry.contentSize.height - containerHeight)

		let desiredTop = rowRange.minY - edgeMargin
		let desiredBottom = rowRange.maxY + edgeMargin

		let targetOffsetY: CGFloat?
		if desiredTop < viewportTop {
			targetOffsetY = max(0, desiredTop - scrollGeometry.contentInsets.top)
		} else if desiredBottom > viewportBottom {
			let bottomAligned = desiredBottom - containerHeight - scrollGeometry.contentInsets.top
			targetOffsetY = min(maxOffset, max(0, bottomAligned))
		} else {
			targetOffsetY = nil
		}

		guard let targetOffsetY, abs(targetOffsetY - scrollGeometry.contentOffset.y) > 0.5 else {
			return
		}
		scrollPosition.scrollTo(y: targetOffsetY)
	}
}

/// Non-selectable inline group heading rendered above the first row of a titled
/// result section (such as another macOS Space or the Default mode Recent group).
private struct ResultSectionHeaderView: View, Equatable {
	let title: String
	let isFirstRow: Bool

	var body: some View {
		Text(title)
			.font(.system(size: ResultListMetrics.sectionHeaderFontSize, weight: .semibold))
			.foregroundStyle(PanelPalette.secondaryText)
			.lineLimit(1)
			.truncationMode(.tail)
			.frame(maxWidth: .infinity, alignment: .leading)
			.padding(.leading, 10)
			.padding(.trailing, 10)
			.padding(.top, ResultListMetrics.sectionHeaderTopPadding(isFirstRow: isFirstRow))
			.padding(.bottom, ResultListMetrics.sectionHeaderBottomPadding)
			.allowsHitTesting(false)
	}
}

private struct ResultRowCell: View {
	let row: ResultRow
	let isSelected: Bool
	let isHovered: Bool
	let fontSize: CGFloat
	let verticalPadding: CGFloat
	let iconVerticalPadding: CGFloat
	let iconSize: CGFloat

	var body: some View {
		ResultRowContent(
			row: row,
			isSelected: isSelected,
			fontSize: fontSize,
			verticalPadding: verticalPadding,
			iconVerticalPadding: iconVerticalPadding,
			iconSize: iconSize
		)
		.equatable()
		.background(
			RoundedRectangle(cornerRadius: 8, style: .continuous)
				.fill(
					isSelected
						? PanelPalette.selectionFill
						: (isHovered ? PanelPalette.hoverFill : Color.clear)
				)
		)
	}
}

private struct ResultRowContent: View, Equatable {
	let row: ResultRow
	let isSelected: Bool
	let fontSize: CGFloat
	let verticalPadding: CGFloat
	let iconVerticalPadding: CGFloat
	let iconSize: CGFloat

	nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
		guard lhs.fontSize == rhs.fontSize,
			lhs.verticalPadding == rhs.verticalPadding,
			lhs.iconVerticalPadding == rhs.iconVerticalPadding,
			lhs.iconSize == rhs.iconSize,
			lhs.row == rhs.row
		else {
			return false
		}
		// Selection only alters content styling when a matched alias or badge is displayed.
		let selectionAffectsContent =
			(lhs.row.matchedAlias.map { !$0.isEmpty } ?? false)
			|| (lhs.row.badge.map { !$0.isEmpty } ?? false)
		return !selectionAffectsContent || lhs.isSelected == rhs.isSelected
	}

	private var resolvedIconKey: String? {
		guard let key = row.iconKey, !key.isEmpty else { return nil }
		return key
	}

	var body: some View {
		HStack(spacing: 8) {
			if let iconKey = resolvedIconKey {
				RowIconView(kind: row.kind, iconKey: iconKey, size: iconSize)
					.equatable()
					.padding(.vertical, iconVerticalPadding)
			}

			VStack(alignment: .leading, spacing: 2) {
				HStack(alignment: .firstTextBaseline, spacing: 6) {
					highlightedTextView(
						row.title,
						spans: row.highlights,
						fontSize: fontSize,
						baseColor: PanelPalette.primaryText,
						highlightColor: PanelPalette.primaryAccent
					)
					.lineLimit(1)
					.truncationMode(.tail)
					.layoutPriority(1)

					if let alias = row.matchedAlias, !alias.isEmpty {
						highlightedTextView(
							alias,
							spans: row.aliasHighlights,
							fontSize: fontSize,
							baseColor: isSelected ? PanelPalette.secondaryText : PanelPalette.tertiaryText,
							highlightColor: isSelected
								? PanelPalette.secondaryAccent
								: PanelPalette.tertiaryAccent,
							prefix: "（",
							suffix: "）"
						)
						.lineLimit(1)
						.truncationMode(.tail)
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
			.padding(.vertical, verticalPadding)

			if let badge = row.badge, !badge.isEmpty {
				Spacer(minLength: 8)

				Text(badge)
					.font(.system(size: 11, weight: .medium))
					.foregroundStyle(isSelected ? Color.primary : PanelPalette.secondaryText)
					.lineLimit(1)
					.fixedSize(horizontal: true, vertical: false)
					.padding(.horizontal, 7)
					.padding(.vertical, 2)
					.background(
						Capsule()
							.fill(isSelected ? PanelPalette.rowBadgeFillSelected : PanelPalette.rowBadgeFill)
					)
			}
		}
		.frame(maxWidth: .infinity, alignment: .leading)
		.padding(.leading, resolvedIconKey == nil ? 10 : 7)
		.padding(.trailing, 10)
	}
}

private struct RowIconView: View, Equatable {
	let kind: RowKind
	let iconKey: String
	let size: CGFloat

	var body: some View {
		if kind == .command || kind == .calculator, iconKey.hasPrefix("symbol:") {
			let symbolName = String(iconKey.dropFirst("symbol:".count))
			let fallback = kind == .calculator ? "equal" : "command"
			SymbolBadgeIconView(symbolName: symbolName, fallbackSymbol: fallback, size: size)
		} else {
			CachedIconImage(iconKey: iconKey, size: size)
		}
	}
}

/// macOS-style squircle icon badge for built-in commands and calculator rows.
///
/// Mirrors the standard 1024x1024 macOS app icon grid (824x824 continuous
/// squircle body with 185.4px corner radius) so symbol-backed rows align
/// optically with native `.app` icons and leave transparent margin for the
/// drop shadow without clipping.
private struct SymbolBadgeIconView: View {
	private static let bodyRatio: CGFloat = 824.0 / 1024.0
	private static let cornerRadiusRatio: CGFloat = 185.4 / 824.0
	private static let rimHighlight = LinearGradient(
		colors: [
			Color.white.opacity(0.32),
			Color.white.opacity(0.04),
		],
		startPoint: .top,
		endPoint: .bottom
	)

	private static var symbolAvailabilityCache: [String: Bool] = [:]

	let symbolName: String
	let fallbackSymbol: String
	let size: CGFloat

	private static func resolveSymbolName(_ symbolName: String, fallback: String) -> String {
		guard !symbolName.isEmpty else { return fallback }
		if let available = symbolAvailabilityCache[symbolName] {
			return available ? symbolName : fallback
		}
		let available = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil) != nil
		symbolAvailabilityCache[symbolName] = available
		return available ? symbolName : fallback
	}

	private var resolvedSymbolName: String {
		Self.resolveSymbolName(symbolName, fallback: fallbackSymbol)
	}

	var body: some View {
		let bodySize = size * Self.bodyRatio
		let cornerRadius = bodySize * Self.cornerRadiusRatio
		let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)

		ZStack {
			// SwiftUI's shadow radius maps close to Gaussian sigma rather than the 2x
			// blur diameter used in 1024px icon templates (blur ~28px, y 12px).
			shape
				.fill(PanelPalette.symbolIconGradient)
				.shadow(
					color: .black.opacity(0.22),
					radius: max(0.5, size * (15.0 / 1024.0)),
					x: 0,
					y: max(0.35, size * (12.0 / 1024.0))
				)
				.overlay(shape.strokeBorder(Self.rimHighlight, lineWidth: 0.5))

			Image(systemName: resolvedSymbolName)
				.font(.system(size: bodySize * 0.54, weight: .medium))
				.foregroundStyle(.white)
				.shadow(
					color: .black.opacity(0.16),
					radius: max(0.5, bodySize * 0.03),
					x: 0,
					y: max(0.25, bodySize * 0.02)
				)
		}
		.frame(width: bodySize, height: bodySize)
		.frame(width: size, height: size)
	}
}

/// Renders plain SwiftUI `Text` directly when there are no highlight spans,
/// falling back to `AttributedString` only when styling matched UTF-8 byte spans.
private func highlightedTextView(
	_ text: String,
	spans: [HighlightSpan],
	fontSize: CGFloat,
	baseColor: Color,
	highlightColor: Color,
	prefix: String = "",
	suffix: String = ""
) -> Text {
	if spans.isEmpty {
		let display = (prefix.isEmpty && suffix.isEmpty) ? text : "\(prefix)\(text)\(suffix)"
		return Text(display)
			.font(.system(size: fontSize, weight: .regular))
			.foregroundStyle(baseColor)
	}
	return Text(
		highlightedText(
			text,
			spans: spans,
			fontSize: fontSize,
			baseColor: baseColor,
			highlightColor: highlightColor,
			prefix: prefix,
			suffix: suffix
		)
	)
}

/// Converts UTF-8 byte `HighlightSpan`s from Rust into a styled `AttributedString`.
private func highlightedText(
	_ text: String,
	spans: [HighlightSpan],
	fontSize: CGFloat,
	baseColor: Color,
	highlightColor: Color,
	prefix: String = "",
	suffix: String = ""
) -> AttributedString {
	let baseFont = Font.system(size: fontSize, weight: .regular)
	var attributed = AttributedString(text)
	attributed.font = baseFont
	attributed.foregroundColor = baseColor

	let utf8 = text.utf8
	for span in spans {
		let startOffset = Int(span.start)
		let endOffset = Int(span.end)
		guard startOffset >= 0, endOffset > startOffset, endOffset <= utf8.count else {
			continue
		}
		let utf8Start = utf8.index(utf8.startIndex, offsetBy: startOffset)
		let utf8End = utf8.index(utf8.startIndex, offsetBy: endOffset)
		guard let strStart = String.Index(utf8Start, within: text),
			let strEnd = String.Index(utf8End, within: text),
			let attrStart = AttributedString.Index(strStart, within: attributed),
			let attrEnd = AttributedString.Index(strEnd, within: attributed)
		else {
			continue
		}
		attributed[attrStart..<attrEnd].font = .system(size: fontSize, weight: .semibold)
		attributed[attrStart..<attrEnd].foregroundColor = highlightColor
	}

	guard !prefix.isEmpty || !suffix.isEmpty else {
		return attributed
	}

	var wrapped = AttributedString()
	if !prefix.isEmpty {
		var leading = AttributedString(prefix)
		leading.font = baseFont
		leading.foregroundColor = baseColor
		wrapped.append(leading)
	}
	wrapped.append(attributed)
	if !suffix.isEmpty {
		var trailing = AttributedString(suffix)
		trailing.font = baseFont
		trailing.foregroundColor = baseColor
		wrapped.append(trailing)
	}
	return wrapped
}

/// Excludes the result list from `LauncherPanel`'s `isMovableByWindowBackground`
/// drag region without intercepting scroll, hover, or click events.
///
/// SwiftUI's backing `HostingScrollView` defaults to `mouseDownCanMoveWindow == true`,
/// which otherwise makes drags inside the list move the entire panel.
private struct WindowDragBlocker: NSViewRepresentable {
	func makeNSView(context: Context) -> NonDraggableView {
		NonDraggableView()
	}

	func updateNSView(_ nsView: NonDraggableView, context: Context) {}

	final class NonDraggableView: NSView {
		override var mouseDownCanMoveWindow: Bool { false }
		override func hitTest(_ point: NSPoint) -> NSView? { nil }
	}
}
