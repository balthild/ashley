import AppKit
import AshleyBridge
import Observation
import SwiftUI

@MainActor
@Observable
private final class SettingsNavigationModel {
	var selectedGroupID: String?

	init(selectedGroupID: String?) {
		self.selectedGroupID = selectedGroupID
	}
}

/// Native settings window controller created on open and destroyed on close.
///
/// Renders every section and control strictly from `SettingsSchema` supplied by
/// `ashley-core`, so adding a preference only requires editing Rust.
@MainActor
final class SettingsWindowController: NSWindowController, NSWindowDelegate {
	private let controller: LauncherController
	private let navigation: SettingsNavigationModel
	private let onClose: () -> Void

	init(
		controller: LauncherController,
		initialGroupID: String?,
		onClose: @escaping () -> Void
	) {
		self.controller = controller
		self.navigation = SettingsNavigationModel(selectedGroupID: initialGroupID)
		self.onClose = onClose

		let window = SettingsWindow(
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
			rootView: SettingsView(controller: controller, navigation: navigation)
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

	func selectGroup(_ groupID: String?) {
		if let groupID {
			navigation.selectedGroupID = groupID
		} else if navigation.selectedGroupID == "about" {
			navigation.selectedGroupID =
				controller.viewState.settingsSchema?.groups.first?.id ?? "general"
		}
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

	func windowDidBecomeKey(_ notification: Notification) {
		controller.refreshPermissions()
		controller.refreshInputSources()
	}

	func windowWillClose(_ notification: Notification) {
		onClose()
	}
}

/// Settings window that clears control focus when clicking outside editable
/// text inputs or pressing Escape.
private final class SettingsWindow: NSWindow {
	override func sendEvent(_ event: NSEvent) {
		if event.type == .leftMouseDown {
			resignFocusIfClickingOutside(event)
		}
		super.sendEvent(event)
	}

	override func cancelOperation(_ sender: Any?) {
		if firstResponder !== self {
			makeFirstResponder(nil)
		}
	}

	private func resignFocusIfClickingOutside(_ event: NSEvent) {
		guard firstResponder !== self else { return }

		let hitView = (contentView?.superview ?? contentView)?.hitTest(event.locationInWindow)
		if let hitView {
			// Let clicks inside editable text inputs keep native caret/selection
			// behavior and direct field-to-field focus transfers.
			if Self.isInsideEditableTextInput(hitView) {
				return
			}
			// Avoid redundant focus churn when clicking inside the already-focused sidebar.
			if let tableView = firstResponder as? NSTableView, hitView.isDescendant(of: tableView) {
				return
			}
		}

		makeFirstResponder(nil)
	}

	private static func isInsideEditableTextInput(_ view: NSView) -> Bool {
		var current: NSView? = view
		while let candidate = current {
			if let textField = candidate as? NSTextField, textField.isEditable, textField.isEnabled {
				return true
			}
			if let textView = candidate as? NSTextView, textView.isEditable {
				return true
			}
			current = candidate.superview
		}
		return false
	}
}

private struct SettingsView: View {
	let controller: LauncherController
	@Bindable var navigation: SettingsNavigationModel

	var body: some View {
		let view = controller.viewState
		Group {
			if let schema = view.settingsSchema {
				NavigationSplitView(columnVisibility: .constant(.all)) {
					List(schema.groups, id: \.id, selection: $navigation.selectedGroupID) { group in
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
							if group.id == "about" {
								AboutSettingsView()
							} else {
								Form {
									ForEach(group.sections, id: \.id) { section in
										sectionView(for: section)
									}

									if group.id == "general" {
										Section("Permissions") {
											accessibilityRow
											screenRecordingRow
										}
									}
								}
								.formStyle(.grouped)
							}
						}
					}
				}
				.onAppear {
					if navigation.selectedGroupID == nil {
						navigation.selectedGroupID = schema.groups.first?.id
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

	@ViewBuilder
	private func sectionView(for section: SettingSection) -> some View {
		let hasTitle = !section.title.isEmpty
		let description = section.description.flatMap { $0.isEmpty ? nil : $0 }

		if !hasTitle && description == nil {
			Section {
				sectionFields(section.fields)
			}
		} else {
			Section {
				sectionFields(section.fields)
			} header: {
				VStack(alignment: .leading, spacing: 2) {
					if hasTitle {
						Text(section.title)
					}
					if let description {
						Text(description)
							.font(.caption)
							.fontWeight(.regular)
							.foregroundStyle(.secondary)
					}
				}
			}
		}
	}

	@ViewBuilder
	private func sectionFields(_ fields: [SettingField]) -> some View {
		ForEach(fields, id: \.key) { field in
			SettingFieldRow(field: field) { newValue in
				controller.dispatch(
					.updateSetting(key: field.key, value: newValue)
				)
			}
		}
	}

	private var accessibilityRow: some View {
		HStack {
			VStack(alignment: .leading, spacing: 2) {
				Text("Accessibility")
				Text("Required to enumerate titles and switch windows across Spaces.")
					.font(.caption)
					.foregroundStyle(.secondary)
			}
			Spacer()
			if controller.accessibilityTrusted {
				HStack(spacing: 4) {
					Image(systemName: "checkmark.circle.fill")
						.accessibilityHidden(true)
					Text("Granted")
				}
				.foregroundStyle(.green)
				.font(.system(size: 12, weight: .medium))
			} else {
				Button("Grant…") {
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

	private var screenRecordingRow: some View {
		HStack {
			VStack(alignment: .leading, spacing: 2) {
				Text("Screen Recording")
				Text("Optional. Reads native window titles instead of accessibility labels.")
					.font(.caption)
					.foregroundStyle(.secondary)
			}
			Spacer()
			if controller.screenRecordingGranted {
				HStack(spacing: 4) {
					Image(systemName: "checkmark.circle.fill")
						.accessibilityHidden(true)
					Text("Granted")
				}
				.foregroundStyle(.green)
				.font(.system(size: 12, weight: .medium))
			} else {
				Button("Grant…") {
					controller.requestScreenRecordingPermission()
					if let url = URL(
						string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
					) {
						NSWorkspace.shared.open(url)
					}
				}
			}
		}
	}

	private func activeGroup(in schema: SettingsSchema) -> SettingGroup? {
		if let id = navigation.selectedGroupID,
			let match = schema.groups.first(where: { $0.id == id })
		{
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
		case "about": return "info.circle"
		default: return "slider.horizontal.3"
		}
	}
}

private struct AboutSettingsView: View {
	private static let repositoryURL = URL(string: "https://github.com/balthild/ashley")!

	private var versionLabel: String {
		let shortVersion: String
		if let bundled = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString")
			as? String,
			!bundled.isEmpty,
			bundled != "0.0.0"
		{
			shortVersion = bundled
		} else {
			shortVersion = AshleyVersion.string
		}

		if let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
			!build.isEmpty
		{
			return "Version \(shortVersion) (\(build))"
		}
		return "Version \(shortVersion)"
	}

	var body: some View {
		Form {
			Section {
				VStack(spacing: 10) {
					AboutAppIconView(size: 64)

					VStack(spacing: 3) {
						Text("Ashley")
							.font(.system(size: 20, weight: .semibold))

						Text(versionLabel)
							.font(.system(size: 12))
							.foregroundStyle(.secondary)
							.textSelection(.enabled)
					}

					Text(
						"A cross-platform application launcher with a unified Rust state machine and native platform shells."
					)
					.font(.system(size: 12))
					.foregroundStyle(.secondary)
					.multilineTextAlignment(.center)
					.frame(maxWidth: 340)
				}
				.frame(maxWidth: .infinity)
				.padding(.vertical, 12)
			}

			Section {
				LabeledContent("License") {
					Text("GNU GPLv3 or later")
						.foregroundStyle(.secondary)
				}

				LabeledContent("Source Code") {
					Link("github.com/balthild/ashley", destination: Self.repositoryURL)
				}
			}
		}
		.formStyle(.grouped)
	}
}

private struct AboutAppIconView: View {
	private static let bodyRatio: CGFloat = 824.0 / 1024.0
	private static let cornerRadiusRatio: CGFloat = 185.4 / 824.0
	private static let skyGradient = LinearGradient(
		colors: [
			Color(hue: 0.56, saturation: 0.50, brightness: 0.90),
			Color(hue: 0.58, saturation: 0.74, brightness: 0.85),
		],
		startPoint: .top,
		endPoint: .bottom
	)
	private static let rimHighlight = LinearGradient(
		colors: [
			Color.white.opacity(0.32),
			Color.white.opacity(0.04),
		],
		startPoint: .top,
		endPoint: .bottom
	)

	let size: CGFloat

	private var hasCustomBundleIcon: Bool {
		let key = Bundle.main.object(forInfoDictionaryKey: "CFBundleIconFile") as? String
		let nameKey = Bundle.main.object(forInfoDictionaryKey: "CFBundleIconName") as? String
		return (key?.isEmpty == false) || (nameKey?.isEmpty == false)
	}

	var body: some View {
		if hasCustomBundleIcon, let appIcon = NSApp.applicationIconImage {
			Image(nsImage: appIcon)
				.resizable()
				.interpolation(.high)
				.frame(width: size, height: size)
		} else {
			let bodySize = size * Self.bodyRatio
			let cornerRadius = bodySize * Self.cornerRadiusRatio
			let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)

			ZStack {
				shape
					.fill(Self.skyGradient)
					.shadow(
						color: .black.opacity(0.22),
						radius: max(0.5, size * (15.0 / 1024.0)),
						x: 0,
						y: max(0.35, size * (12.0 / 1024.0))
					)
					.overlay(shape.strokeBorder(Self.rimHighlight, lineWidth: 0.5))

				Image(systemName: "magnifyingglass")
					.font(.system(size: bodySize * 0.50, weight: .medium))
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

			PaddedTextField(
				text: $draft,
				font: monospaced
					? .monospacedSystemFont(ofSize: 12, weight: .regular)
					: .systemFont(ofSize: 13),
				accessibilityLabel: label,
				onSubmit: {
					onCommit(draft)
				}
			)
			.frame(width: 140)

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
				PaddedTextField(
					text: $newEntry,
					placeholder: "New entry…",
					accessibilityLabel: "New entry",
					onSubmit: {
						appendNewEntry()
					}
				)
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

/// `NSTextFieldCell` subclass that adds extra inner padding inside the native square bezel.
///
/// `NSTextFieldCell.edit` and `select` delegate to `drawingRect(forBounds:)`, so overriding
/// `cellSize(forBounds:)` and `drawingRect(forBounds:)` keeps display and editing geometry aligned.
private final class PaddedTextFieldCell: NSTextFieldCell {
	var textInsets = NSEdgeInsets(top: 3, left: 5, bottom: 3, right: 5)

	override func cellSize(forBounds rect: NSRect) -> NSSize {
		var size = super.cellSize(forBounds: rect)
		size.height += textInsets.top + textInsets.bottom
		size.width += textInsets.left + textInsets.right
		return size
	}

	override func drawingRect(forBounds rect: NSRect) -> NSRect {
		let inset = NSRect(
			x: rect.origin.x + textInsets.left,
			y: rect.origin.y + textInsets.top,
			width: max(0, rect.size.width - textInsets.left - textInsets.right),
			height: max(0, rect.size.height - textInsets.top - textInsets.bottom)
		)
		return super.drawingRect(forBounds: inset)
	}
}

/// Native AppKit text field with customizable inner padding and IME-safe Return handling.
private struct PaddedTextField: NSViewRepresentable {
	@Binding var text: String
	var placeholder: String = ""
	var font: NSFont = .systemFont(ofSize: 13)
	var accessibilityLabel: String = ""
	var insets: NSEdgeInsets = NSEdgeInsets(top: 3, left: 5, bottom: 3, right: 5)
	var onSubmit: () -> Void = {}

	func makeCoordinator() -> Coordinator {
		Coordinator(self)
	}

	func makeNSView(context: Context) -> NSTextField {
		let field = NSTextField(frame: .zero)
		let cell = PaddedTextFieldCell(textCell: text)
		cell.textInsets = insets
		cell.isEditable = true
		cell.isSelectable = true
		cell.isBezeled = true
		cell.bezelStyle = .squareBezel
		cell.drawsBackground = true
		cell.backgroundColor = .textBackgroundColor
		cell.textColor = .controlTextColor
		cell.usesSingleLineMode = true
		cell.isScrollable = true
		cell.wraps = false
		cell.lineBreakMode = .byClipping
		cell.focusRingType = .default
		cell.font = font
		cell.placeholderString = placeholder
		cell.alignment = .left
		field.cell = cell
		field.bezelStyle = .squareBezel
		field.font = font
		field.alignment = .left
		field.placeholderString = placeholder
		field.delegate = context.coordinator
		field.setAccessibilityLabel(accessibilityLabel.isEmpty ? placeholder : accessibilityLabel)
		field.setContentHuggingPriority(.defaultLow, for: .horizontal)
		field.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
		field.setContentHuggingPriority(.required, for: .vertical)
		field.setContentCompressionResistancePriority(.required, for: .vertical)
		return field
	}

	func updateNSView(_ nsView: NSTextField, context: Context) {
		context.coordinator.parent = self
		if let cell = nsView.cell as? PaddedTextFieldCell {
			cell.textInsets = insets
		}
		if nsView.font != font {
			nsView.font = font
		}
		if nsView.placeholderString != placeholder {
			nsView.placeholderString = placeholder
		}
		let isComposing = (nsView.currentEditor() as? NSTextView)?.hasMarkedText() ?? false
		if !isComposing && nsView.stringValue != text {
			nsView.stringValue = text
		}
	}

	func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSTextField, context: Context) -> CGSize?
	{
		let height = max(22, nsView.intrinsicContentSize.height)
		let width = proposal.replacingUnspecifiedDimensions(
			by: CGSize(width: 140, height: height)
		).width
		return CGSize(width: width, height: height)
	}

	@MainActor
	final class Coordinator: NSObject, NSTextFieldDelegate {
		var parent: PaddedTextField

		init(_ parent: PaddedTextField) {
			self.parent = parent
		}

		func controlTextDidChange(_ notification: Notification) {
			guard let field = notification.object as? NSTextField else { return }
			if let editor = field.currentEditor() as? NSTextView, editor.hasMarkedText() {
				return
			}
			parent.text = field.stringValue
		}

		func controlTextDidEndEditing(_ notification: Notification) {
			guard let field = notification.object as? NSTextField else { return }
			if parent.text != field.stringValue {
				parent.text = field.stringValue
			}
		}

		func control(
			_ control: NSControl,
			textView: NSTextView,
			doCommandBy commandSelector: Selector
		) -> Bool {
			if textView.hasMarkedText() {
				return false
			}
			switch commandSelector {
			case #selector(NSResponder.insertNewline(_:)),
				#selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)):
				parent.onSubmit()
				return true
			case #selector(NSResponder.cancelOperation(_:)):
				control.window?.makeFirstResponder(nil)
				return true
			default:
				return false
			}
		}
	}
}
