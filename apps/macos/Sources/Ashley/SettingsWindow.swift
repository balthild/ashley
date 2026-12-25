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
		if NSApp.isHidden {
			NSApp.unhide(nil)
		}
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
		controller.handleSelfWindowStateChanged(refreshList: false)
	}

	func windowDidBecomeMain(_ notification: Notification) {
		controller.handleSelfWindowStateChanged(refreshList: false)
	}

	func windowDidMiniaturize(_ notification: Notification) {
		controller.handleSelfWindowStateChanged(refreshList: false)
	}

	func windowDidDeminiaturize(_ notification: Notification) {
		controller.handleSelfWindowStateChanged(refreshList: false)
	}

	func windowWillClose(_ notification: Notification) {
		onClose()
	}
}

/// Settings window that clears control focus when clicking outside editable
/// text inputs or pressing Escape, and clears registered table selections on blur.
private final class SettingsWindow: NSWindow {
	private final class WeakTableFocusScope {
		weak var value: TableFocusScope?

		init(_ value: TableFocusScope) {
			self.value = value
		}
	}

	private var tableFocusScopes: [ObjectIdentifier: WeakTableFocusScope] = [:]

	func registerTableFocusScope(_ scope: TableFocusScope) {
		tableFocusScopes = tableFocusScopes.filter { $0.value.value != nil }
		tableFocusScopes[ObjectIdentifier(scope)] = WeakTableFocusScope(scope)
	}

	override func sendEvent(_ event: NSEvent) {
		if event.type == .leftMouseDown {
			resignFocusIfClickingOutside(event)
		}
		super.sendEvent(event)
	}

	@discardableResult
	override func makeFirstResponder(_ responder: NSResponder?) -> Bool {
		let previous = firstResponder
		let isKeyboardFocus = NSApp.currentEvent?.type == .keyDown
		let didChange = super.makeFirstResponder(responder)
		if didChange, previous !== firstResponder {
			scheduleTableFocusSync(
				enteredTableView: isKeyboardFocus ? (firstResponder as? NSTableView) : nil
			)
		}
		return didChange
	}

	override func resignKey() {
		super.resignKey()
		scheduleTableFocusSync()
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
			// Keep focus when clicking inside the active table or its own `+`/`−`
			// buttons so clicking `−` can act on the selected row before blur.
			// Skip this exemption while editing text so clicking outside the field
			// commits the inline editor immediately.
			if !Self.isEditableTextResponder(firstResponder),
				isClickInsideActiveTableScope(event, hitView: hitView)
			{
				return
			}
			// Avoid redundant focus churn when clicking inside the already-focused sidebar.
			if let tableView = firstResponder as? NSTableView, hitView.isDescendant(of: tableView) {
				return
			}
		}

		makeFirstResponder(nil)
	}

	private func isClickInsideActiveTableScope(_ event: NSEvent, hitView: NSView) -> Bool {
		for entry in tableFocusScopes.values {
			guard let scope = entry.value, scope.isFocused(in: self) else { continue }
			if let tableView = scope.tableView, hitView.isDescendant(of: tableView) {
				return true
			}
			if scope.containsActionButtonClick(event) {
				return true
			}
		}
		return false
	}

	private func scheduleTableFocusSync(enteredTableView: NSTableView? = nil) {
		DispatchQueue.main.async { [weak self] in
			guard let self else { return }
			self.tableFocusScopes = self.tableFocusScopes.filter { $0.value.value != nil }
			for entry in self.tableFocusScopes.values {
				guard let scope = entry.value else { continue }
				if !scope.isFocused(in: self) {
					scope.onLoseFocus?()
				} else if let enteredTableView,
					scope.tableView === enteredTableView,
					self.firstResponder === enteredTableView
				{
					scope.onGainKeyboardFocus?()
				}
			}
		}
	}

	private static func isEditableTextResponder(_ responder: NSResponder?) -> Bool {
		if let textField = responder as? NSTextField, textField.isEditable, textField.isEnabled {
			return true
		}
		if let textView = responder as? NSTextView, textView.isEditable {
			return true
		}
		return false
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
				sectionContent(for: section)
			}
		} else {
			Section {
				sectionContent(for: section)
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
	private func sectionContent(for section: SettingSection) -> some View {
		// Render a sole `StringList` field as a direct child of `Section` so macOS
		// grouped forms give the `Table` full edge-to-edge card chrome.
		if section.fields.count == 1,
			let field = section.fields.first,
			case (.stringList, .stringList(let values)) = (field.kind, field.value)
		{
			StringListTable(
				values: values,
				onUpdate: { newValues in
					controller.dispatch(
						.updateSetting(key: field.key, value: .stringList(values: newValues))
					)
				}
			)
		} else {
			sectionFields(section.fields)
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
			VStack(alignment: .leading, spacing: 8) {
				fieldTitle
				StringListTable(
					values: values,
					onUpdate: { onUpdate(.stringList(values: $0)) }
				)
			}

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

// MARK: - String List Table

private struct StringListTable: View {
	let values: [String]
	let onUpdate: ([String]) -> Void

	@State private var selectedRowID: RowID?
	@State private var lastSelectedIndex: Int?
	@State private var draftID: UUID?
	@State private var focusScope = TableFocusScope()

	private enum RowID: Hashable {
		case saved(Int)
		case draft(UUID)
	}

	private struct TableRow: Identifiable {
		let id: RowID
		let content: Content

		enum Content {
			case saved(String)
			case draft(UUID)
		}
	}

	private var rows: [TableRow] {
		var result = values.enumerated().map { index, value in
			TableRow(id: .saved(index), content: .saved(value))
		}
		if let draftID {
			result.append(TableRow(id: .draft(draftID), content: .draft(draftID)))
		}
		return result
	}

	private var tableSelection: Binding<RowID?> {
		Binding(
			get: { selectedRowID },
			set: { newValue in
				switch newValue {
				case .saved(let index):
					selectedRowID = newValue
					lastSelectedIndex = index
				case .draft(let id) where id == draftID:
					selectedRowID = newValue
				default:
					selectedRowID = nil
				}
			}
		)
	}

	private var savedSelection: Binding<RowID?> {
		Binding(
			get: {
				if case .saved = selectedRowID {
					return selectedRowID
				}
				return nil
			},
			set: { selectedRowID = $0 }
		)
	}

	var body: some View {
		Group {
			if values.isEmpty && draftID == nil {
				EmptyTable(
					actions: TableActions(
						addHelp: "Add entry",
						removeHelp: "Remove selected entry",
						focusScope: focusScope,
						onAdd: startAdding,
						selection: .constant(nil),
						onRemove: { _ in }
					)
				)
			} else {
				Table(rows, selection: tableSelection) {
					TableColumn("") { row in
						switch row.content {
						case .saved(let value):
							Text(value)
								.lineLimit(1)
								.truncationMode(.middle)
								.frame(maxWidth: .infinity, alignment: .leading)
								.background(TableViewLocator(scope: focusScope))

						case .draft(let id):
							InlineTableTextField(
								placeholder: "New entry…",
								accessibilityLabel: "New entry",
								onCommit: { text, reason in
									commitDraft(id: id, text: text, reason: reason)
								},
								onCancel: {
									cancelDraft(id: id)
								}
							)
							.background(TableViewLocator(scope: focusScope))
							.id(id)
						}
					}
				}
				.tableColumnHeaders(.hidden)
				.onDeleteCommand {
					guard draftID == nil, let selectedRowID else { return }
					removeRow(selectedRowID)
				}
				// Attached to the table rather than placed beside it in its own row: a form row
				// has a minimum height, so a short row of buttons would sit in a box far taller
				// than its content.
				.safeAreaInset(edge: .bottom, spacing: 0) {
					TableActions(
						addHelp: "Add entry",
						removeHelp: "Remove selected entry",
						addDisabled: draftID != nil,
						focusScope: focusScope,
						onAdd: startAdding,
						selection: savedSelection,
						onRemove: removeRow
					)
				}
			}
		}
		.onAppear {
			focusScope.onLoseFocus = {
				if draftID == nil, selectedRowID != nil {
					selectedRowID = nil
				}
			}
			focusScope.onGainKeyboardFocus = {
				selectDefaultRowOnKeyboardFocus()
			}
		}
		.onChange(of: values.count) { _, _ in
			if case .saved(let index) = selectedRowID, !values.indices.contains(index) {
				selectedRowID = nil
			}
			if let lastSelectedIndex, !values.indices.contains(lastSelectedIndex) {
				self.lastSelectedIndex = nil
			}
		}
	}

	private func selectDefaultRowOnKeyboardFocus() {
		guard draftID == nil, selectedRowID == nil, !values.isEmpty else { return }
		let targetIndex: Int
		if let lastSelectedIndex, values.indices.contains(lastSelectedIndex) {
			targetIndex = lastSelectedIndex
		} else {
			targetIndex = 0
		}
		selectedRowID = .saved(targetIndex)
		lastSelectedIndex = targetIndex
		focusScope.tableView?.scrollRowToVisible(targetIndex)
	}

	private func startAdding() {
		guard draftID == nil else { return }
		focusScope.pendingFocusAddButton = false
		focusScope.pendingFocusIgnoredButton = nil
		let id = UUID()
		draftID = id
		selectedRowID = .draft(id)
	}

	private func commitDraft(id: UUID, text: String, reason: DraftCommitReason) {
		guard draftID == id else { return }
		let tableView = focusScope.tableView
		let settingsWindow = tableView?.window as? SettingsWindow
		draftID = nil

		let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
		var next = values
		var savedIndex: Int?
		if !trimmed.isEmpty {
			if let existingIndex = next.firstIndex(of: trimmed) {
				savedIndex = existingIndex
			} else {
				next.append(trimmed)
				savedIndex = next.count - 1
				onUpdate(next)
			}
		}

		switch reason {
		case .returnKey:
			if let savedIndex {
				selectedRowID = .saved(savedIndex)
				lastSelectedIndex = savedIndex
				if let tableView {
					settingsWindow?.makeFirstResponder(tableView)
					DispatchQueue.main.async {
						focusScope.tableView?.scrollRowToVisible(savedIndex)
					}
				}
			} else {
				if selectedRowID == .draft(id) {
					selectedRowID = nil
				}
				focusAddButton(in: settingsWindow, isEmpty: next.isEmpty)
			}

		case .focusLoss:
			if selectedRowID == .draft(id) {
				selectedRowID = nil
			}
		}
	}

	private func cancelDraft(id: UUID) {
		guard draftID == id else { return }
		let settingsWindow = focusScope.tableView?.window as? SettingsWindow
		draftID = nil
		if selectedRowID == .draft(id) {
			selectedRowID = nil
		}
		focusAddButton(in: settingsWindow, isEmpty: values.isEmpty)
	}

	private func focusAddButton(in settingsWindow: SettingsWindow?, isEmpty: Bool) {
		guard let settingsWindow else { return }
		if !isEmpty {
			if let addButton = focusScope.addButton as? NSButton {
				addButton.isEnabled = true
				if addButton.canBecomeKeyView, settingsWindow.makeFirstResponder(addButton) {
					return
				}
			}
			settingsWindow.makeFirstResponder(nil)
		} else {
			// Switching back to `EmptyTable` mounts a new `+` button on the next update pass.
			// Ignore the outgoing `Table`'s `+` button so its final `updateNSView` before
			// teardown does not consume the pending focus request.
			focusScope.pendingFocusAddButton = true
			focusScope.pendingFocusIgnoredButton = focusScope.addButton
			settingsWindow.makeFirstResponder(nil)
		}
	}

	private func removeRow(_ id: RowID) {
		guard case .saved(let index) = id, values.indices.contains(index) else { return }
		let tableView = focusScope.tableView
		let settingsWindow = (tableView?.window ?? focusScope.removeButton?.window) as? SettingsWindow
		var next = values
		next.remove(at: index)
		onUpdate(next)

		if next.isEmpty {
			selectedRowID = nil
			lastSelectedIndex = nil
			focusAddButton(in: settingsWindow, isEmpty: true)
		} else {
			let nextIndex = min(index, next.count - 1)
			selectedRowID = .saved(nextIndex)
			lastSelectedIndex = nextIndex
			if let tableView {
				settingsWindow?.makeFirstResponder(tableView)
				DispatchQueue.main.async {
					focusScope.tableView?.scrollRowToVisible(nextIndex)
				}
			}
		}
	}
}

/// A one-row table standing in for a table with nothing in it.
private struct EmptyTable: View {
	let actions: TableActions<Never>

	private struct Placeholder: Identifiable {
		var id: Int { 0 }
	}

	var body: some View {
		Table([Placeholder()]) {
			TableColumn("") { _ in
				Text("No Items")
					.foregroundStyle(.secondary)
					.frame(maxWidth: .infinity, alignment: .center)
			}
		}
		.tableColumnHeaders(.hidden)
		.safeAreaInset(edge: .bottom, spacing: 0) {
			actions
		}
	}
}

/// Tracks a settings `Table`'s backing `NSTableView` and `+`/`−` buttons so
/// `SettingsWindow` can clear row selection on blur while keeping selection alive
/// across mouse clicks and keyboard `Tab` navigation into those buttons.
@MainActor
private final class TableFocusScope {
	weak var tableView: NSTableView?
	weak var addButton: NSView?
	weak var removeButton: NSView?
	var pendingFocusAddButton = false
	weak var pendingFocusIgnoredButton: NSView?
	var onLoseFocus: (() -> Void)?
	var onGainKeyboardFocus: (() -> Void)?

	func containsActionButtonClick(_ event: NSEvent) -> Bool {
		for button in [addButton, removeButton].compactMap({ $0 }) {
			guard button.window != nil else { continue }
			let point = button.convert(event.locationInWindow, from: nil)
			if button.bounds.contains(point) {
				return true
			}
		}
		return false
	}

	func isFocused(in window: NSWindow) -> Bool {
		guard window.isKeyWindow, let responderView = window.firstResponder as? NSView else {
			return false
		}
		if let tableView, responderView === tableView || responderView.isDescendant(of: tableView) {
			return true
		}
		for button in [addButton, removeButton].compactMap({ $0 }) {
			if responderView === button || responderView.isDescendant(of: button) {
				return true
			}
		}
		return false
	}
}

/// Zero-sized bridge placed inside a `Table` cell to locate its enclosing `NSTableView`.
private struct TableViewLocator: NSViewRepresentable {
	let scope: TableFocusScope

	final class LocatorView: NSView {
		var scope: TableFocusScope?

		override func hitTest(_ point: NSPoint) -> NSView? { nil }

		override func viewDidMoveToSuperview() {
			super.viewDidMoveToSuperview()
			attach()
		}

		override func viewDidMoveToWindow() {
			super.viewDidMoveToWindow()
			attach()
		}

		func attach() {
			guard let scope else { return }
			var current: NSView? = self
			while let candidate = current {
				if let tableView = candidate as? NSTableView {
					scope.tableView = tableView
					break
				}
				current = candidate.superview
			}
			if let settingsWindow = window as? SettingsWindow {
				settingsWindow.registerTableFocusScope(scope)
			}
		}
	}

	func makeNSView(context: Context) -> LocatorView {
		let view = LocatorView(frame: .zero)
		view.scope = scope
		return view
	}

	func updateNSView(_ nsView: LocatorView, context: Context) {
		nsView.scope = scope
		nsView.attach()
	}
}

/// The strip of `+` and `−` buttons attached under a table via `safeAreaInset`.
private struct TableActions<ID: Hashable>: View {
	let addHelp: String
	let removeHelp: String
	var addDisabled: Bool = false
	var focusScope: TableFocusScope? = nil
	let onAdd: () -> Void
	let selection: Binding<ID?>
	let onRemove: (ID) -> Void

	var body: some View {
		HStack(spacing: 4) {
			TableActionButton(
				systemImage: "plus",
				accessibilityLabel: "Add",
				help: addHelp,
				isEnabled: !addDisabled,
				onAttach: { button in
					guard let focusScope, let settingsWindow = button.window as? SettingsWindow else {
						return
					}
					focusScope.addButton = button
					settingsWindow.registerTableFocusScope(focusScope)
					if focusScope.pendingFocusAddButton,
						button !== focusScope.pendingFocusIgnoredButton,
						button.isEnabled
					{
						focusScope.pendingFocusAddButton = false
						focusScope.pendingFocusIgnoredButton = nil
						DispatchQueue.main.async {
							guard button.window === settingsWindow, button.canBecomeKeyView else { return }
							settingsWindow.makeFirstResponder(button)
						}
					}
				},
				action: onAdd
			)

			Divider()
				.frame(height: 16)

			TableActionButton(
				systemImage: "minus",
				accessibilityLabel: "Remove",
				help: removeHelp,
				isEnabled: selection.wrappedValue != nil,
				onAttach: { button in
					guard let focusScope, let settingsWindow = button.window as? SettingsWindow else {
						return
					}
					focusScope.removeButton = button
					settingsWindow.registerTableFocusScope(focusScope)
				},
				action: {
					guard let identifier = selection.wrappedValue else { return }
					onRemove(identifier)
				}
			)

			Spacer(minLength: 0)
		}
		.frame(height: 24)
		.padding(.horizontal, 5)
		.background(.primary.opacity(0.037))
		.overlay(alignment: .top) {
			// Continues the table header's bottom border, which AppKit draws one point tall
			// in the label colour at roughly 6.5%.
			Rectangle()
				.fill(Color.primary.opacity(0.065))
				.frame(height: 1)
		}
	}
}

/// Borderless AppKit button used in `TableActions` so keyboard `Tab` focus lands on a
/// real `NSButton` responder tracked by `TableFocusScope`.
private struct TableActionButton: NSViewRepresentable {
	let systemImage: String
	let accessibilityLabel: String
	let help: String
	let isEnabled: Bool
	let onAttach: (NSButton) -> Void
	let action: () -> Void

	func makeCoordinator() -> Coordinator {
		Coordinator(action: action)
	}

	func makeNSView(context: Context) -> TableActionNSButton {
		let button = TableActionNSButton(frame: NSRect(x: 0, y: 0, width: 20, height: 20))
		button.cell = TableActionNSButtonCell(textCell: "")
		button.isBordered = false
		button.imagePosition = .imageOnly
		button.imageScaling = .scaleNone
		button.focusRingType = .default
		let symbolConfig = NSImage.SymbolConfiguration(pointSize: 11, weight: .medium)
		let image = NSImage(
			systemSymbolName: systemImage,
			accessibilityDescription: accessibilityLabel
		)?.withSymbolConfiguration(symbolConfig)
		image?.isTemplate = true
		button.image = image
		button.toolTip = help
		button.setAccessibilityLabel(accessibilityLabel)
		button.isEnabled = isEnabled
		button.target = context.coordinator
		button.action = #selector(Coordinator.handleClick)
		button.onMoveToWindow = onAttach
		button.updateTint(highlighted: false)
		return button
	}

	func updateNSView(_ nsView: TableActionNSButton, context: Context) {
		context.coordinator.action = action
		nsView.onMoveToWindow = onAttach
		nsView.isEnabled = isEnabled
		nsView.toolTip = help
		onAttach(nsView)
	}

	func sizeThatFits(
		_ proposal: ProposedViewSize,
		nsView: TableActionNSButton,
		context: Context
	) -> CGSize? {
		CGSize(width: 20, height: 20)
	}

	@MainActor
	final class Coordinator: NSObject {
		var action: () -> Void

		init(action: @escaping () -> Void) {
			self.action = action
		}

		@objc func handleClick() {
			action()
		}
	}
}

private final class TableActionNSButtonCell: NSButtonCell {
	override init(textCell string: String) {
		super.init(textCell: string)
		highlightsBy = []
		showsStateBy = []
	}

	@available(*, unavailable)
	required init(coder: NSCoder) {
		fatalError("init(coder:) is not supported")
	}

	override var isHighlighted: Bool {
		didSet {
			(controlView as? TableActionNSButton)?.updateTint(highlighted: isHighlighted)
		}
	}
}

private final class TableActionNSButton: NSButton {
	var onMoveToWindow: ((NSButton) -> Void)?

	override var isEnabled: Bool {
		didSet {
			updateTint(highlighted: cell?.isHighlighted ?? false)
		}
	}

	override var intrinsicContentSize: NSSize {
		NSSize(width: 20, height: 20)
	}

	override var focusRingMaskBounds: NSRect {
		bounds
	}

	override func drawFocusRingMask() {
		NSBezierPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), xRadius: 4, yRadius: 4).fill()
	}

	override func viewDidMoveToWindow() {
		super.viewDidMoveToWindow()
		onMoveToWindow?(self)
	}

	func updateTint(highlighted: Bool) {
		if !isEnabled {
			contentTintColor = NSColor.secondaryLabelColor.withAlphaComponent(0.6)
		} else if highlighted {
			contentTintColor = NSColor.labelColor.withAlphaComponent(0.9)
		} else {
			contentTintColor = NSColor.labelColor.withAlphaComponent(0.7)
		}
	}
}

/// `NSTextField` subclass that focuses itself once after moving into a window.
private final class AutoFocusingTextField: NSTextField {
	private var didRequestInitialFocus = false

	override func viewDidMoveToWindow() {
		super.viewDidMoveToWindow()
		guard !didRequestInitialFocus, window != nil else { return }
		didRequestInitialFocus = true
		DispatchQueue.main.async { [weak self] in
			guard let self, let window = self.window else { return }
			self.scrollToVisible(self.bounds)
			window.makeFirstResponder(self)
		}
	}
}

private enum DraftCommitReason {
	case returnKey
	case focusLoss
}

/// Inline AppKit text field mounted inside a new `Table` row.
///
/// Uses a borderless `NSTextField` with `textBackgroundColor` and exact single-line height
/// (matching macOS System Settings editable tables such as Network DNS), owning its draft
/// text directly in AppKit to avoid re-evaluating the surrounding SwiftUI `Table` on every
/// keystroke while committing on IME-safe Return or focus loss, swallowing Tab/Shift-Tab,
/// and cancelling on Escape.
private struct InlineTableTextField: NSViewRepresentable {
	var placeholder: String = ""
	var font: NSFont = .systemFont(ofSize: NSFont.systemFontSize)
	var accessibilityLabel: String = ""
	var onCommit: (String, DraftCommitReason) -> Void
	var onCancel: () -> Void

	func makeCoordinator() -> Coordinator {
		Coordinator(self)
	}

	func makeNSView(context: Context) -> AutoFocusingTextField {
		let field = AutoFocusingTextField(frame: .zero)
		field.isEditable = true
		field.isSelectable = true
		field.isBezeled = false
		field.isBordered = false
		field.drawsBackground = true
		field.backgroundColor = .textBackgroundColor
		field.textColor = .controlTextColor
		field.usesSingleLineMode = true
		field.cell?.isScrollable = true
		field.cell?.wraps = false
		field.lineBreakMode = .byClipping
		field.focusRingType = .none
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

	func updateNSView(_ nsView: AutoFocusingTextField, context: Context) {
		context.coordinator.parent = self
	}

	func sizeThatFits(
		_ proposal: ProposedViewSize,
		nsView: AutoFocusingTextField,
		context: Context
	) -> CGSize? {
		let intrinsicHeight = nsView.intrinsicContentSize.height
		let height = intrinsicHeight > 0 ? intrinsicHeight : 16
		let width = proposal.replacingUnspecifiedDimensions(
			by: CGSize(width: 240, height: height)
		).width
		return CGSize(width: width, height: height)
	}

	@MainActor
	final class Coordinator: NSObject, NSTextFieldDelegate {
		var parent: InlineTableTextField
		private var didFinish = false

		init(_ parent: InlineTableTextField) {
			self.parent = parent
		}

		func controlTextDidEndEditing(_ notification: Notification) {
			guard !didFinish, let field = notification.object as? NSTextField else { return }
			didFinish = true
			let value = (notification.userInfo?["NSFieldEditor"] as? NSText)?.string ?? field.stringValue
			parent.onCommit(value, .focusLoss)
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
				guard !didFinish else { return true }
				didFinish = true
				let value = textView.string
				control.refusesFirstResponder = true
				parent.onCommit(value, .returnKey)
				return true
			case #selector(NSResponder.insertTab(_:)),
				#selector(NSResponder.insertBacktab(_:)):
				return true
			case #selector(NSResponder.cancelOperation(_:)):
				guard !didFinish else { return true }
				didFinish = true
				control.refusesFirstResponder = true
				parent.onCancel()
				return true
			default:
				return false
			}
		}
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
