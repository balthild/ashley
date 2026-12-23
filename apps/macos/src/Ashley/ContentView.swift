import AshleyBridge
import SwiftUI

struct ContentView: View {
	var body: some View {
		HStack(spacing: 12) {
			Image(systemName: "magnifyingglass")
				.font(.system(size: 18, weight: .medium))
				.foregroundStyle(.secondary)

			Text("Ashley")
				.font(.system(size: 18, weight: .medium))

			Spacer()

			Text("core \(AshleyVersion.string)")
				.font(.system(size: 12, design: .monospaced))
				.foregroundStyle(.secondary)
		}
		.padding(.horizontal, 18)
		.padding(.vertical, 14)
		.frame(maxWidth: .infinity, maxHeight: .infinity)
	}
}
