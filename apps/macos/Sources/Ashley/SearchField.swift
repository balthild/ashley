import AppKit
import SwiftUI

/// IME-safe AppKit text field wrapped for SwiftUI.
///
/// Inspects `NSTextView.hasMarkedText()` before intercepting navigation or
/// confirmation keys so CJK input method composition (candidate selection,
/// commit, and cancel) is never hijacked.
struct SearchField: NSViewRepresentable {
	let text: String
	let placeholder: String
	let fontSize: CGFloat
	let focusToken: Int
	let onTextChange: (String) -> Void
	let onNavigate: (Int32) -> Void
	let onConfirm: () -> Void
	let onCancel: () -> Void
	let onBackspaceOnEmpty: () -> Void
	var onTab: () -> Bool = { false }

	func makeCoordinator() -> Coordinator {
		Coordinator(self)
	}

	func makeNSView(context: Context) -> NSTextField {
		let field = NSTextField(string: text)
		field.delegate = context.coordinator
		field.isBordered = false
		field.isBezeled = false
		field.drawsBackground = false
		field.focusRingType = .none
		field.font = .systemFont(ofSize: fontSize, weight: .regular)
		field.textColor = .labelColor
		field.placeholderAttributedString = Self.attributedPlaceholder(placeholder, fontSize: fontSize)
		context.coordinator.lastAppliedFontSize = fontSize
		context.coordinator.lastAppliedPlaceholder = placeholder
		field.lineBreakMode = .byTruncatingTail
		field.usesSingleLineMode = true
		field.cell?.isScrollable = true
		field.cell?.wraps = false
		return field
	}

	func updateNSView(_ nsView: NSTextField, context: Context) {
		context.coordinator.parent = self
		if context.coordinator.lastAppliedFontSize != fontSize {
			nsView.font = .systemFont(ofSize: fontSize, weight: .regular)
		}
		if context.coordinator.lastAppliedFontSize != fontSize
			|| context.coordinator.lastAppliedPlaceholder != placeholder
		{
			nsView.placeholderAttributedString = Self.attributedPlaceholder(
				placeholder,
				fontSize: fontSize
			)
			context.coordinator.lastAppliedFontSize = fontSize
			context.coordinator.lastAppliedPlaceholder = placeholder
		}

		let isComposing = (nsView.currentEditor() as? NSTextView)?.hasMarkedText() ?? false
		// Skip mutating a live field editor on the synchronous dismissal frame. `hidePanel`
		// clears `LauncherFieldEditor` on the next runloop turn after `orderOut(nil)` commits.
		let deferHiddenClear = nsView.window?.isVisible == false && nsView.currentEditor() != nil
		if !isComposing && !deferHiddenClear && nsView.stringValue != text {
			if let editor = nsView.currentEditor() as? NSTextView {
				// Mutate the attached `NSTextView` directly rather than `nsView.stringValue`,
				// because setting `stringValue` on an active `NSControl` calls `abortEditing`
				// and tears down and reactivates `NSTextInputContext`.
				editor.string = text
				let end = (text as NSString).length
				let endRange = NSRange(location: end, length: 0)
				editor.selectedRange = endRange
				editor.scrollRangeToVisible(endRange)
				nsView.needsDisplay = true
				if text.isEmpty {
					editor.undoManager?.removeAllActions()
				}
			} else {
				nsView.stringValue = text
			}
		}

		if context.coordinator.lastFocusToken != focusToken {
			context.coordinator.lastFocusToken = focusToken
			DispatchQueue.main.async {
				guard let window = nsView.window, window.isVisible else { return }
				if nsView.currentEditor() == nil {
					window.makeFirstResponder(nsView)
				}
				if let editor = nsView.currentEditor() as? NSTextView {
					let end = (nsView.stringValue as NSString).length
					editor.selectedRange = NSRange(location: end, length: 0)
				}
			}
		}
	}

	private static func attributedPlaceholder(
		_ text: String,
		fontSize: CGFloat
	) -> NSAttributedString {
		NSAttributedString(
			string: text,
			attributes: [
				.font: NSFont.systemFont(ofSize: fontSize, weight: .regular),
				.foregroundColor: PanelPalette.placeholderNSColor,
			]
		)
	}

	@MainActor
	final class Coordinator: NSObject, NSTextFieldDelegate {
		var parent: SearchField
		var lastFocusToken: Int = -1
		var lastAppliedFontSize: CGFloat?
		var lastAppliedPlaceholder: String?

		init(_ parent: SearchField) {
			self.parent = parent
		}

		func controlTextDidChange(_ notification: Notification) {
			guard let field = notification.object as? NSTextField,
				field.window?.isVisible == true
			else {
				return
			}
			if let editor = field.currentEditor() as? NSTextView, editor.hasMarkedText() {
				return
			}
			parent.onTextChange(field.stringValue)
		}

		func control(
			_ control: NSControl,
			textView: NSTextView,
			doCommandBy commandSelector: Selector
		) -> Bool {
			// Never intercept keys while a CJK IME composition session is active.
			if textView.hasMarkedText() {
				return false
			}

			switch commandSelector {
			case #selector(NSResponder.moveUp(_:)):
				parent.onNavigate(-1)
				return true
			case #selector(NSResponder.moveDown(_:)):
				parent.onNavigate(1)
				return true
			case #selector(NSResponder.insertNewline(_:)),
				#selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)):
				parent.onConfirm()
				return true
			case #selector(NSResponder.cancelOperation(_:)):
				parent.onCancel()
				return true
			case #selector(NSResponder.deleteBackward(_:)):
				if let field = control as? NSTextField, field.stringValue.isEmpty {
					parent.onBackspaceOnEmpty()
					return true
				}
				return false
			case #selector(NSResponder.insertTab(_:)):
				return parent.onTab()
			default:
				return false
			}
		}
	}
}
