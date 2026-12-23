import AppKit
import AshleyBridge
import SwiftUI

/// Native settings window controller created on open and destroyed on close.
///
/// Renders every section and control strictly from `SettingsSchema` supplied by
/// `ashley-core`, so adding a preference only requires editing Rust.
@MainActor
final class SettingsWindowController: NSWindowController, NSWindowDelegate {
	private let onClose: () -> Void

	init(controller: LauncherController, onClose: @escaping () -> Void) {
		self.onClose = onClose

		let window = NSWindow(
			contentRect: NSRect(x: 0, y: 0, width: 640, height: 480),
			styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
			backing: .buffered,
			defer: false
		)
		window.title = "Ashley Settings"
		window.toolbarStyle = .unified
		// Keep an empty `NSToolbar` installed after `.toolbar(removing: .sidebarToggle)` removes
		// the default sidebar toggle item, preserving the unified titlebar height and detail-pane
		// title alignment.
		window.toolbar = NSToolbar(identifier: "AshleySettingsToolbar")
		window.isReleasedWhenClosed = false
		// `NavigationSplitView` requires `.fullSizeContentView` and `NSHostingController` so its
		// full-height sidebar and tracking divider integrate cleanly into the unified titlebar.
		window.contentViewController = NSHostingController(
			rootView: SettingsView(controller: controller)
		)
		window.setContentSize(NSSize(width: 640, height: 480))
		window.center()

		super.init(window: window)
		window.delegate = self
	}

	@available(*, unavailable)
	required init?(coder: NSCoder) {
		fatalError("init(coder:) is not supported")
	}

	func showAndActivate() {
		if let window {
			if window.isMiniaturized {
				window.deminiaturize(nil)
			}
			window.makeKeyAndOrderFront(nil)
		}
		NSApp.activate(ignoringOtherApps: true)
	}

	func windowWillClose(_ notification: Notification) {
		onClose()
	}
}

private struct SettingsView: View {
	let controller: LauncherController
	@State private var selectedGroupID: String?

	var body: some View {
		let view = controller.viewState
		Group {
			if let schema = view.settingsSchema {
				NavigationSplitView(columnVisibility: .constant(.all)) {
					List(schema.groups, id: \.id, selection: $selectedGroupID) { group in
						Label(group.title, systemImage: iconName(forGroup: group.id))
							.tag(group.id)
					}
					.listStyle(.sidebar)
					// Keep `.toolbar(removing: .sidebarToggle)` before `.navigationSplitViewColumnWidth`
					// so SwiftUI preserves the sidebar width constraints.
					.toolbar(removing: .sidebarToggle)
					.navigationSplitViewColumnWidth(min: 150, ideal: 170, max: 210)
				} detail: {
					VStack(spacing: 0) {
						if let status = view.statusMessage {
							HStack(spacing: 8) {
								Image(systemName: "exclamationmark.triangle.fill")
									.foregroundStyle(.orange)
								Text(status)
									.font(.system(size: 12))
								Spacer()
							}
							.padding(.horizontal, 16)
							.padding(.vertical, 8)
							.background(Color.orange.opacity(0.14))
						}

						if let group = activeGroup(in: schema) {
							Form {
								Section(group.title) {
									ForEach(group.fields, id: \.key) { field in
										SettingFieldRow(field: field) { newValue in
											controller.dispatch(
												.updateSetting(key: field.key, value: newValue)
											)
										}
									}
								}

								if group.id == "general" {
									Section("macOS Permissions") {
										accessibilityRow
									}
								}
							}
							.formStyle(.grouped)
						}
					}
				}
				.onAppear {
					if selectedGroupID == nil {
						selectedGroupID = schema.groups.first?.id
					}
				}
			} else {
				Text("Settings unavailable")
					.foregroundStyle(.secondary)
					.frame(maxWidth: .infinity, maxHeight: .infinity)
			}
		}
		.frame(minWidth: 540, minHeight: 380)
	}

	private var accessibilityRow: some View {
		HStack {
			VStack(alignment: .leading, spacing: 2) {
				Text("Accessibility Access")
				Text("Required to enumerate titles and switch windows across Spaces.")
					.font(.caption)
					.foregroundStyle(.secondary)
			}
			Spacer()
			if controller.accessibilityTrusted {
				Label("Granted", systemImage: "checkmark.circle.fill")
					.foregroundStyle(.green)
					.font(.system(size: 12, weight: .medium))
			} else {
				Button("Grant Permission…") {
					controller.requestAccessibilityPermission()
					if let url = URL(
						string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
					) {
						NSWorkspace.shared.open(url)
					}
				}
			}
		}
	}

	private func activeGroup(in schema: SettingsSchema) -> SettingGroup? {
		if let id = selectedGroupID, let match = schema.groups.first(where: { $0.id == id }) {
			return match
		}
		return schema.groups.first
	}

	private func iconName(forGroup id: String) -> String {
		switch id {
		case "general": return "gearshape"
		case "appearance": return "paintbrush"
		case "matching": return "character.book.closed"
		case "files": return "folder"
		case "dictionary": return "book"
		default: return "slider.horizontal.3"
		}
	}
}

private struct SettingFieldRow: View {
	let field: SettingField
	let onUpdate: (SettingValue) -> Void

	var body: some View {
		switch (field.kind, field.value) {
		case (.toggle, .bool(let current)):
			Toggle(
				isOn: Binding(
					get: { current },
					set: { onUpdate(.bool(value: $0)) }
				)
			) {
				fieldTitle
			}

		case (.slider(let minVal, let maxVal, let step), .int(let current)):
			VStack(alignment: .leading, spacing: 6) {
				HStack {
					fieldTitle
					Spacer()
					Text("\(current)")
						.font(.system(size: 12, weight: .medium, design: .monospaced))
						.foregroundStyle(.secondary)
				}
				Slider(
					value: Binding(
						get: { Double(current) },
						set: { onUpdate(.int(value: Int32($0.rounded()))) }
					),
					in: Double(minVal)...Double(maxVal),
					step: Double(max(1, step))
				)
			}

		case (.select(let options), .text(let current)):
			Picker(
				selection: Binding(
					get: { current },
					set: { onUpdate(.text(value: $0)) }
				)
			) {
				ForEach(options, id: \.value) { option in
					Text(option.label).tag(option.value)
				}
			} label: {
				fieldTitle
			}

		case (.text, .text(let current)):
			TextSettingRow(
				label: field.label,
				description: field.description,
				value: current,
				monospaced: false,
				onCommit: { onUpdate(.text(value: $0)) }
			)

		case (.hotkey, .text(let current)):
			HotkeySettingRow(
				label: field.label,
				description: field.description,
				value: current,
				onCommit: { onUpdate(.text(value: $0)) }
			)

		case (.stringList, .stringList(let values)):
			StringListSettingRow(
				label: field.label,
				description: field.description,
				values: values,
				onUpdate: { onUpdate(.stringList(values: $0)) }
			)

		default:
			fieldTitle
		}
	}

	private var fieldTitle: some View {
		VStack(alignment: .leading, spacing: 2) {
			Text(field.label)
			if !field.description.isEmpty {
				Text(field.description)
					.font(.caption)
					.foregroundStyle(.secondary)
			}
		}
	}
}

private struct HotkeySettingRow: View {
	let label: String
	let description: String
	let value: String
	let onCommit: (String) -> Void

	@State private var isRecording = false
	@State private var monitor: Any?

	var body: some View {
		HStack(alignment: .center, spacing: 10) {
			VStack(alignment: .leading, spacing: 2) {
				Text(label)
				if !description.isEmpty {
					Text(description)
						.font(.caption)
						.foregroundStyle(.secondary)
				}
			}

			Spacer()

			Button {
				if isRecording {
					stopRecording()
				} else {
					startRecording()
				}
			} label: {
				Text(isRecording ? "Press shortcut…" : HotKeyChord.displayString(for: value))
					.font(.system(size: 12, weight: .medium, design: .monospaced))
					.padding(.horizontal, 10)
					.padding(.vertical, 4)
					.frame(minWidth: 112)
					.background(
						RoundedRectangle(cornerRadius: 6, style: .continuous)
							.fill(isRecording ? Color.accentColor.opacity(0.22) : Color.primary.opacity(0.08))
					)
					.overlay(
						RoundedRectangle(cornerRadius: 6, style: .continuous)
							.strokeBorder(isRecording ? Color.accentColor : Color.clear, lineWidth: 1)
					)
			}
			.buttonStyle(.plain)
		}
		.onDisappear {
			stopRecording()
		}
	}

	private func startRecording() {
		stopRecording()
		isRecording = true
		monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
			// Escape cancels shortcut recording without modifying the current binding.
			if event.keyCode == 53 {
				stopRecording()
				return nil
			}
			if let recorded = HotKeyChord.spec(from: event) {
				onCommit(recorded)
				stopRecording()
				return nil
			}
			return nil
		}
	}

	private func stopRecording() {
		if let existing = monitor {
			NSEvent.removeMonitor(existing)
			monitor = nil
		}
		isRecording = false
	}
}

private struct TextSettingRow: View {
	let label: String
	let description: String
	let value: String
	let monospaced: Bool
	let onCommit: (String) -> Void

	@State private var draft: String

	init(
		label: String,
		description: String,
		value: String,
		monospaced: Bool,
		onCommit: @escaping (String) -> Void
	) {
		self.label = label
		self.description = description
		self.value = value
		self.monospaced = monospaced
		self.onCommit = onCommit
		self._draft = State(initialValue: value)
	}

	var body: some View {
		HStack(alignment: .center, spacing: 10) {
			VStack(alignment: .leading, spacing: 2) {
				Text(label)
				if !description.isEmpty {
					Text(description)
						.font(.caption)
						.foregroundStyle(.secondary)
				}
			}

			Spacer()

			// Grouped `Form` forces trailing alignment on labeled `TextField` controls even when
			// `.multilineTextAlignment(.leading)` is set; `.labelsHidden()` opts out of grouped
			// form alignment so typed text stays left-aligned.
			TextField(label, text: $draft)
				.labelsHidden()
				.textFieldStyle(.roundedBorder)
				.multilineTextAlignment(.leading)
				.font(monospaced ? .system(size: 12, design: .monospaced) : .system(size: 13))
				.frame(width: 140)
				.onSubmit {
					onCommit(draft)
				}

			if draft != value {
				Button("Apply") {
					onCommit(draft)
				}
			}
		}
		.onChange(of: value) { _, updated in
			draft = updated
		}
	}
}

private struct StringListSettingRow: View {
	let label: String
	let description: String
	let values: [String]
	let onUpdate: ([String]) -> Void

	@State private var newEntry = ""

	var body: some View {
		VStack(alignment: .leading, spacing: 8) {
			VStack(alignment: .leading, spacing: 2) {
				Text(label)
				if !description.isEmpty {
					Text(description)
						.font(.caption)
						.foregroundStyle(.secondary)
				}
			}

			ForEach(Array(values.enumerated()), id: \.offset) { index, item in
				HStack {
					Text(item)
						.font(.system(size: 12, design: .monospaced))
						.lineLimit(1)
						.truncationMode(.middle)
					Spacer()
					Button(role: .destructive) {
						var next = values
						next.remove(at: index)
						onUpdate(next)
					} label: {
						Image(systemName: "minus.circle")
					}
					.buttonStyle(.plain)
					.foregroundStyle(.secondary)
				}
				.padding(.horizontal, 8)
				.padding(.vertical, 4)
				.background(.quaternary.opacity(0.6), in: RoundedRectangle(cornerRadius: 6))
			}

			HStack(spacing: 6) {
				// Grouped `Form` treats the `TextField` title as an external label and right-aligns
				// the field text; `.labelsHidden()` with an explicit `prompt` keeps the placeholder
				// inside the field and restores left alignment.
				TextField("Add entry…", text: $newEntry, prompt: Text("Add entry…"))
					.labelsHidden()
					.textFieldStyle(.roundedBorder)
					.multilineTextAlignment(.leading)
					.onSubmit {
						appendNewEntry()
					}
				Button("Add") {
					appendNewEntry()
				}
				.disabled(newEntry.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
			}
		}
	}

	private func appendNewEntry() {
		let trimmed = newEntry.trimmingCharacters(in: .whitespacesAndNewlines)
		guard !trimmed.isEmpty else { return }
		var next = values
		if !next.contains(trimmed) {
			next.append(trimmed)
			onUpdate(next)
		}
		newEntry = ""
	}
}
