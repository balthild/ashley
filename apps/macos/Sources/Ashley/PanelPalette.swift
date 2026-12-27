import AppKit
import SwiftUI

/// Neutral translucent color tokens shared across the floating launcher panels.
///
/// Explicit alpha-blended black avoids macOS vibrant gray compositing, which
/// otherwise washes out over the panel's translucent backdrop.
enum PanelPalette {
	static let backdropFill = Color(white: 0.98).opacity(0.56)
	static let footerFill = Color.white.opacity(0.72)

	static let placeholderNSColor = NSColor.black.withAlphaComponent(0.38)

	static let primaryText = Color.black.opacity(0.88)
	static let primaryAccent = Color.oklch(0.538, 0.124, 249.8)

	static let secondaryText = Color.black.opacity(0.58)
	static let secondaryAccent = primaryAccent.opacity(0.74)

	static let tertiaryText = Color.black.opacity(0.42)
	static let tertiaryAccent = primaryAccent.opacity(0.55)

	static let icon = Color.black.opacity(0.52)

	static let modePillFill = Color.oklch(0.622, 0.108, 255.9)

	static let symbolIconGradient = LinearGradient(
		colors: [
			.oklch(0.763, 0.095, 244.2),
			.oklch(0.620, 0.143, 260.4),
		],
		startPoint: .top,
		endPoint: .bottom
	)

	static let keycapFill = Color.black.opacity(0.08)
	static let detailTagFill = Color.black.opacity(0.08)

	static let rowBadgeFill = Color.black.opacity(0.05)
	static let rowBadgeFillSelected = Color.black.opacity(0.09)

	static let hoverFill = Color.black.opacity(0.06)
	static let pressedFill = Color.black.opacity(0.12)

	static let selectionFill = Color.black.opacity(0.11)

	static let divider = Color.black.opacity(0.10)
}

extension Color {
	/// Builds an sRGB color from OKLCH (`l` in `0...1`, `c` >= 0, `h` in degrees).
	///
	/// Kept file-private so custom chromatic colors stay centralized in `PanelPalette`.
	fileprivate static func oklch(_ l: Double, _ c: Double, _ h: Double, opacity: Double = 1) -> Color
	{
		let rad = h * .pi / 180
		let a = c * cos(rad)
		let b = c * sin(rad)

		// Björn Ottosson OKLab -> LMS' -> linear sRGB inverse transform.
		let l_ = l + 0.3963377774 * a + 0.2158037573 * b
		let m_ = l - 0.1055613458 * a - 0.0638541728 * b
		let s_ = l - 0.0894841775 * a - 1.2914855480 * b

		let lm = l_ * l_ * l_
		let mm = m_ * m_ * m_
		let sm = s_ * s_ * s_

		let r = +4.0767416621 * lm - 3.3077115913 * mm + 0.2309699292 * sm
		let g = -1.2684380046 * lm + 2.6097574011 * mm - 0.3413193965 * sm
		let bl = -0.0041960863 * lm - 0.7034186147 * mm + 1.7076147010 * sm

		return Color(
			.sRGBLinear,
			red: min(max(r, 0), 1),
			green: min(max(g, 0), 1),
			blue: min(max(bl, 0), 1),
			opacity: opacity
		)
	}
}
