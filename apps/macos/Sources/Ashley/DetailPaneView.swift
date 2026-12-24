import AppKit
import AshleyBridge
import SwiftUI

/// Horizontal split detail pane rendering structured dictionary entries,
/// file metadata previews, or informational messages emitted by `ashley-core`.
struct DetailPaneView: View {
	let pane: DetailPane
	let fontSize: CGFloat

	var body: some View {
		switch pane {
		case .dictionary(let entry):
			DictionaryDetailView(entry: entry, fontSize: fontSize)
		case .filePreview(let name, let path, let isDir, let sizeBytes, let modifiedUnixSecs):
			FilePreviewDetailView(
				name: name,
				path: path,
				isDir: isDir,
				sizeBytes: sizeBytes,
				modifiedUnixSecs: modifiedUnixSecs,
				fontSize: fontSize
			)
		case .message(let title, let body):
			VStack(spacing: 8) {
				Text(title)
					.font(.system(size: fontSize + 1, weight: .semibold))
				Text(body)
					.font(.system(size: max(11, fontSize - 1)))
					.foregroundStyle(PanelPalette.secondaryText)
					.multilineTextAlignment(.center)
					.textSelection(.enabled)
			}
			.padding(24)
			.frame(maxWidth: .infinity, maxHeight: .infinity)
		}
	}
}

private struct DictionaryDetailView: View {
	let entry: DictEntry
	let fontSize: CGFloat

	var body: some View {
		ScrollView(.vertical) {
			VStack(alignment: .leading, spacing: 14) {
				VStack(alignment: .leading, spacing: 6) {
					HStack(alignment: .firstTextBaseline, spacing: 8) {
						Text(entry.headword)
							.font(.system(size: fontSize + 8, weight: .bold))

						Spacer(minLength: 8)

						if let source = entry.source, !source.isEmpty {
							Text(source)
								.font(.system(size: 11, weight: .medium))
								.foregroundStyle(PanelPalette.secondaryText)
								.padding(.horizontal, 7)
								.padding(.vertical, 2)
								.background(PanelPalette.chipFill, in: Capsule())
						}
					}

					if !entry.phonetics.isEmpty {
						HStack(spacing: 10) {
							ForEach(Array(entry.phonetics.enumerated()), id: \.offset) { _, phonetic in
								HStack(spacing: 4) {
									if let label = phonetic.label, !label.isEmpty {
										Text(label)
											.font(.system(size: 11, weight: .semibold))
											.foregroundStyle(PanelPalette.secondaryText)
									}
									Text(phonetic.text)
										.font(.system(size: max(12, fontSize - 1), design: .monospaced))
										.foregroundStyle(PanelPalette.secondaryText)
								}
							}
						}
					}
				}

				if !entry.groups.isEmpty {
					ForEach(Array(entry.groups.enumerated()), id: \.offset) { _, group in
						VStack(alignment: .leading, spacing: 8) {
							if !group.partOfSpeech.isEmpty {
								Text(group.partOfSpeech)
									.font(.system(size: 11, weight: .semibold))
									.foregroundStyle(Color.accentColor)
									.padding(.horizontal, 7)
									.padding(.vertical, 2)
									.background(Color.accentColor.opacity(0.14), in: Capsule())
							}

							ForEach(Array(group.senses.enumerated()), id: \.offset) { senseIdx, sense in
								VStack(alignment: .leading, spacing: 4) {
									HStack(alignment: .top, spacing: 6) {
										Text("\(senseIdx + 1).")
											.font(.system(size: fontSize, weight: .medium))
											.foregroundStyle(PanelPalette.secondaryText)
										Text(sense.definition)
											.font(.system(size: fontSize))
											.fixedSize(horizontal: false, vertical: true)
									}

									ForEach(Array(sense.examples.enumerated()), id: \.offset) { _, example in
										VStack(alignment: .leading, spacing: 2) {
											Text("“\(example.text)”")
												.font(.system(size: max(11, fontSize - 1)).italic())
												.foregroundStyle(PanelPalette.secondaryText)
											if let translation = example.translation, !translation.isEmpty {
												Text(translation)
													.font(.system(size: max(11, fontSize - 1.5)))
													.foregroundStyle(PanelPalette.tertiaryText)
											}
										}
										.padding(.leading, 18)
									}

									if !sense.synonyms.isEmpty {
										Text("Synonyms: \(sense.synonyms.joined(separator: ", "))")
											.font(.system(size: max(11, fontSize - 2)))
											.foregroundStyle(PanelPalette.secondaryText)
											.padding(.leading, 18)
									}
								}
							}
						}
					}
				} else if let raw = entry.rawText, !raw.isEmpty {
					Text(raw)
						.font(.system(size: fontSize))
						.fixedSize(horizontal: false, vertical: true)
				}
			}
			.padding(16)
			.frame(maxWidth: .infinity, alignment: .leading)
			.textSelection(.enabled)
		}
	}
}

private struct FilePreviewDetailView: View {
	let name: String
	let path: String
	let isDir: Bool
	let sizeBytes: UInt64?
	let modifiedUnixSecs: Int64?
	let fontSize: CGFloat

	var body: some View {
		ScrollView(.vertical) {
			VStack(alignment: .leading, spacing: 14) {
				HStack {
					Spacer()
					Image(nsImage: IconCache.shared.icon(forKey: "file:\(path)"))
						.resizable()
						.interpolation(.high)
						.aspectRatio(contentMode: .fit)
						.frame(width: 72, height: 72)
					Spacer()
				}
				.padding(.top, 8)

				Text(name)
					.font(.system(size: fontSize + 3, weight: .semibold))
					.frame(maxWidth: .infinity, alignment: .center)
					.multilineTextAlignment(.center)
					.textSelection(.enabled)

				Rectangle()
					.fill(PanelPalette.divider)
					.frame(height: 1)

				VStack(alignment: .leading, spacing: 8) {
					metadataRow(label: "Kind", value: isDir ? "Folder" : fileExtensionKind)
					if let sizeBytes {
						metadataRow(
							label: "Size",
							value: ByteCountFormatter.string(fromByteCount: Int64(sizeBytes), countStyle: .file)
						)
					}
					if let modifiedUnixSecs {
						metadataRow(
							label: "Modified",
							value: formattedDate(unixSeconds: modifiedUnixSecs)
						)
					}
					metadataRow(label: "Path", value: path)
				}
			}
			.padding(16)
			.frame(maxWidth: .infinity, alignment: .leading)
		}
	}

	private var fileExtensionKind: String {
		let ext = URL(fileURLWithPath: path).pathExtension
		return ext.isEmpty ? "File" : "\(ext.uppercased()) File"
	}

	private func metadataRow(label: String, value: String) -> some View {
		VStack(alignment: .leading, spacing: 2) {
			Text(label)
				.font(.system(size: 11, weight: .medium))
				.foregroundStyle(PanelPalette.secondaryText)
			Text(value)
				.font(.system(size: max(11.5, fontSize - 1)))
				.foregroundStyle(.primary)
				.textSelection(.enabled)
		}
	}

	private func formattedDate(unixSeconds: Int64) -> String {
		let date = Date(timeIntervalSince1970: TimeInterval(unixSeconds))
		return date.formatted(date: .abbreviated, time: .shortened)
	}
}
