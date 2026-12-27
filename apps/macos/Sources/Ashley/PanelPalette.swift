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
	static let primaryAccent = Color(hue: 0.58, saturation: 0.76, brightness: 0.70)
	static let secondaryText = Color.black.opacity(0.58)
	static let secondaryAccent = primaryAccent.opacity(0.74)
	static let tertiaryText = Color.black.opacity(0.42)
	static let tertiaryAccent = primaryAccent.opacity(0.55)
	static let icon = Color.black.opacity(0.52)
	static let modePillFill = Color(hue: 0.595, saturation: 0.55, brightness: 0.78)
	static let symbolBadgeGradient = LinearGradient(
		colors: [
			Color(hue: 0.575, saturation: 0.47, brightness: 0.92),
			Color(hue: 0.605, saturation: 0.63, brightness: 0.86),
		],
		startPoint: .top,
		endPoint: .bottom
	)
	static let chipFill = Color.black.opacity(0.08)
	static let badgeFill = Color.black.opacity(0.05)
	static let badgeFillSelected = Color.black.opacity(0.09)
	static let hoverFill = Color.black.opacity(0.06)
	static let pressedFill = Color.black.opacity(0.12)
	static let selectionFill = Color.black.opacity(0.11)
	static let divider = Color.black.opacity(0.10)
}
