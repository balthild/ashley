import AppKit
import AshleyBridge
import SwiftUI

/// Non-`NSView` forwarding target for `NSTextInputContext`.
///
/// On macOS 14+, `-[NSTextInputContext activate]` unconditionally invokes
/// `-[TUINSCursorUIController activate:]` with `self.client`. When `client` is an
/// `NSView`, `TextInputUIMacHelper` attaches `TUINSWindow` (backed by an out-of-process
/// `ViewBridge` `NSRemoteView` to `CursorUIViewService`) and registers KVO on the host
/// window's `"visible"` keypath. On a `.nonactivatingPanel` in an `LSUIElement` app,
/// those `ViewBridge` transactions stall Ashley's `SLSConnection` behind 500 ms
/// `SLSCATransaction` fences during `orderOut(nil)`, `CA::Transaction::commit()`, and
/// `-[TUINSWindow close]`.
///
/// `-[TUINSCursorUIController activate:]` checks `[client isKindOfClass:[NSView class]]`
/// and exits before setting `client`, registering KVO, or connecting `ViewBridge` when
/// `client` is not an `NSView`. Forwarding `NSTextInputClient` through a plain `NSObject`
/// bypasses `TUINSWindow` while preserving full IME marked-text composition, candidate
/// window geometry (`firstRect`), and key-command routing on `NSTextView`.
@MainActor
private final class TextInputClientProxy: NSObject, @preconcurrency NSTextInputClient {
	private weak var target: NSTextView?

	init(target: NSTextView) {
		self.target = target
		super.init()
	}

	func insertText(_ string: Any, replacementRange: NSRange) {
		target?.insertText(string, replacementRange: replacementRange)
	}

	func doCommand(by selector: Selector) {
		target?.doCommand(by: selector)
	}

	func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
		target?.setMarkedText(
			string,
			selectedRange: selectedRange,
			replacementRange: replacementRange
		)
	}

	func unmarkText() {
		target?.unmarkText()
	}

	func selectedRange() -> NSRange {
		target?.selectedRange() ?? NSRange(location: NSNotFound, length: 0)
	}

	func markedRange() -> NSRange {
		target?.markedRange() ?? NSRange(location: NSNotFound, length: 0)
	}

	func hasMarkedText() -> Bool {
		target?.hasMarkedText() ?? false
	}

	func attributedSubstring(
		forProposedRange range: NSRange,
		actualRange: NSRangePointer?
	) -> NSAttributedString? {
		target?.attributedSubstring(forProposedRange: range, actualRange: actualRange)
	}

	func validAttributesForMarkedText() -> [NSAttributedString.Key] {
		target?.validAttributesForMarkedText() ?? []
	}

	func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
		target?.firstRect(forCharacterRange: range, actualRange: actualRange) ?? .zero
	}

	func characterIndex(for point: NSPoint) -> Int {
		target?.characterIndex(for: point) ?? NSNotFound
	}

	func attributedString() -> NSAttributedString {
		target?.attributedString() ?? NSAttributedString()
	}

	func fractionOfDistanceThroughGlyph(for point: NSPoint) -> CGFloat {
		target?.fractionOfDistanceThroughGlyph(for: point) ?? 0
	}

	func baselineDeltaForCharacter(at anIndex: Int) -> CGFloat {
		target?.baselineDeltaForCharacter(at: anIndex) ?? 0
	}

	func windowLevel() -> Int {
		target?.window?.level.rawValue ?? 0
	}

	func drawsVerticallyForCharacter(at charIndex: Int) -> Bool {
		target?.drawsVerticallyForCharacter(at: charIndex) ?? false
	}

	func documentVisibleRect() -> NSRect {
		target?.enclosingScrollView?.documentVisibleRect ?? target?.visibleRect ?? .zero
	}
}

/// Persistent AppKit field editor isolated from `TUINSCursorUIController` and kept
/// attached as `firstResponder` across launcher hide/show cycles.
///
/// In an `LSUIElement` app with `.nonactivatingPanel`, `makeKeyAndOrderFront(nil)` runs
/// `-[NSTextInputContext activate]` (`HIToolbox:ActivateTSMDocument`) before WindowServer
/// delivers the asynchronous key-focus `CGNotification` (`TSMHandleCGNotification`). If
/// the previous session detached the field editor via `makeFirstResponder(nil)` or
/// destroyed its `NSTextInputContext`, `HIToolbox` clears its saved deactivated document
/// slot, so `TSMSimulateAppActivated` skips immediate activation and arms a 250 ms
/// `InstallActivateTSMDocument_Timer` that buffers early IME keystrokes. Keeping the
/// field editor and its `NSTextInputContext` attached across `orderOut(nil)` preserves
/// that slot for instant reactivation on subsequent summons, while a one-shot post-focus
/// `activate()` covers the initial cold summon.
@MainActor
final class LauncherFieldEditor: NSTextView {
	private var clientProxy: TextInputClientProxy?
	private var managedInputContext: NSTextInputContext?
	private var hasCompletedKeyFocusActivation = false
	private var needsPostKeyFocusActivation = false

	convenience init() {
		self.init(frame: .zero)
		isFieldEditor = true
	}

	override var inputContext: NSTextInputContext? {
		if let managedInputContext {
			return managedInputContext
		}
		let proxy = TextInputClientProxy(target: self)
		let context = NSTextInputContext(client: proxy)
		clientProxy = proxy
		managedInputContext = context
		return context
	}

	override func keyDown(with event: NSEvent) {
		if needsPostKeyFocusActivation {
			needsPostKeyFocusActivation = false
			hasCompletedKeyFocusActivation = true
			inputContext?.activate()
		}
		super.keyDown(with: event)
	}

	/// Arms a one-shot `inputContext?.activate()` after WindowServer grants key focus
	/// when no prior deactivated `TSMDocument` slot is available for this editor.
	func armKeyFocusActivationIfNeeded(force: Bool = false) {
		if force || !hasCompletedKeyFocusActivation {
			needsPostKeyFocusActivation = true
		}
	}

	/// Completes the pending one-shot `TSMDocument` activation once the host panel is
	/// visible and key, cancelling HIToolbox's 250 ms activation timer early.
	func activateInputContextIfNeeded() {
		guard needsPostKeyFocusActivation,
			let window,
			window.isVisible,
			window.isKeyWindow,
			window.firstResponder === self
		else {
			return
		}
		needsPostKeyFocusActivation = false
		hasCompletedKeyFocusActivation = true
		inputContext?.activate()
	}

	/// Clears uncommitted IME composition, text, and undo state after `orderOut(nil)`
	/// without resigning `firstResponder` or tearing down `NSTextInputContext`.
	func clearSessionText() {
		if hasMarkedText() {
			inputContext?.discardMarkedText()
			unmarkText()
		}
		if !string.isEmpty {
			string = ""
			selectedRange = NSRange(location: 0, length: 0)
			(delegate as? NSView)?.needsDisplay = true
		}
		undoManager?.removeAllActions()
	}

	/// Clears active IME composition and detaches from `firstResponder` on app exit.
	func detachForTermination() {
		needsPostKeyFocusActivation = false
		if hasMarkedText() {
			inputContext?.discardMarkedText()
			unmarkText()
		}
		if window?.firstResponder === self {
			window?.makeFirstResponder(nil)
		}
	}
}

@MainActor
final class LauncherPanel: NSPanel {
	/// Fraction down from the top of the cursor screen's visible frame where the
	/// panel's top edge anchors when summoned.
	private static let topAnchorRatio: CGFloat = 0.22

	static let searchBarHeight: CGFloat = 60
	static let footerBarHeight: CGFloat = 36
	private static let chromeDividerHeight: CGFloat = 2
	private static let emptyListHeight: CGFloat = 100
	private static let maxExpandedListHeight: CGFloat = 440
	private static let expandedSplitHeight: CGFloat = 460

	private let controller: LauncherController
	let actionMenuPanel: ActionMenuPanel
	let footerMenuPanel: FooterMenuPanel
	private let searchFieldEditor = LauncherFieldEditor()
	private var keyMonitor: Any?

	private var currentPanelWidth: CGFloat
	private var currentTier: WindowTier = .compact
	private var currentHasDetailPane = false
	private var currentResultCount = 0
	private var currentListLayoutKey: ListLayoutKey?
	private var currentEstimatedListHeight: CGFloat = 0
	private var measuredListHeight: CGFloat?
	private var latestReportedListMeasurement: (key: ListLayoutKey, height: CGFloat)?

	private var pendingAsyncResizeTarget: NSSize?
	private var postShowActivationTask: Task<Void, Never>?
	private var visibilityGeneration: UInt64 = 0
	private var actionMenuWasKeyBeforeHide = false
	private(set) var isHideTeardownPending = false

	init(controller: LauncherController) {
		self.controller = controller
		self.actionMenuPanel = ActionMenuPanel(controller: controller)
		self.footerMenuPanel = FooterMenuPanel { [weak controller] item in
			controller?.triggerFooterMenuItem(item)
		}
		let initialWidth = CGFloat(controller.config.panelWidth)
		self.currentPanelWidth = initialWidth
		let contentRect = NSRect(
			origin: .zero,
			size: NSSize(width: initialWidth, height: Self.searchBarHeight)
		)

		// `.titled` and `.fullSizeContentView` are required to keep the native window rim highlight
		// and rounded-corner clipping for `.behindWindow` materials. The title bar and window buttons
		// are hidden below so the panel still presents as a floating launcher card.
		super.init(
			contentRect: contentRect,
			styleMask: [.titled, .fullSizeContentView, .nonactivatingPanel],
			backing: .buffered,
			defer: false
		)

		isFloatingPanel = true
		level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.mainMenuWindow)) + 1)
		collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary, .stationary]
		titlebarAppearsTransparent = true
		titleVisibility = .hidden
		for button in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] {
			standardWindowButton(button)?.isHidden = true
		}
		hasShadow = true
		isMovableByWindowBackground = true
		canHide = false
		hidesOnDeactivate = false
		isReleasedWhenClosed = false

		let hostingView = NSHostingView(rootView: ContentView(controller: controller))
		// `.fullSizeContentView` makes AppKit report the hidden title bar as a safe-area inset,
		// which SwiftUI honours with empty space at the top unless cleared here.
		hostingView.safeAreaRegions = []
		// `LauncherPanel` owns window sizing directly; clearing hosting-view sizing constraints
		// keeps stale SwiftUI min/max constraints from resisting dynamic height shrinks.
		hostingView.sizingOptions = []

		if #available(macOS 26.0, *) {
			// Adopt native Liquid Glass on macOS 26+, embedding the SwiftUI host via
			// `NSGlassEffectView.contentView` so glass z-ordering stays intact.
			isOpaque = false
			backgroundColor = .clear
			let glassView = NSGlassEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			glassView.contentView = hostingView
			contentView = glassView
		} else {
			// On macOS 15, an opaque titled window preserves the native rim highlight while
			// letting a `.behindWindow` `NSVisualEffectView` (`.popover`) clip cleanly to
			// the window shape and stay legible over dark windows.
			isOpaque = true
			backgroundColor = .windowBackgroundColor

			let visualEffect = NSVisualEffectView(frame: NSRect(origin: .zero, size: contentRect.size))
			visualEffect.material = .popover
			visualEffect.blendingMode = .behindWindow
			visualEffect.state = .active

			hostingView.frame = visualEffect.bounds
			hostingView.autoresizingMask = [.width, .height]
			visualEffect.addSubview(hostingView)

			contentView = visualEffect
		}
		installKeyMonitor()
	}

	override var canBecomeKey: Bool { true }

	/// Returns the panel's dedicated field editor for AppKit text fields.
	func fieldEditor(for client: Any?) -> NSTextView? {
		guard client is NSTextField else { return nil }
		return searchFieldEditor
	}

	/// Removes the local keyboard monitor, hides child panels, and detaches any
	/// active field editors before process teardown.
	func teardown() {
		postShowActivationTask?.cancel()
		postShowActivationTask = nil
		isHideTeardownPending = false
		actionMenuPanel.dismiss(from: self, deferEditorCleanupToParent: true)
		footerMenuPanel.dismiss(from: self)
		if let monitor = keyMonitor {
			NSEvent.removeMonitor(monitor)
			keyMonitor = nil
		}
		actionMenuPanel.detachFieldEditorForTermination()
		searchFieldEditor.detachForTermination()
	}

	/// Hides both child menu panels and the launcher panel itself.
	///
	/// Orders the window out first so Ashley immediately resigns key focus, then
	/// clears any uncommitted IME marked text and search text on the next runloop
	/// turn while keeping `searchFieldEditor` attached as `firstResponder` before
	/// `onTeardownComplete` restores the previous OS input source.
	func hidePanel(onTeardownComplete: (() -> Void)? = nil) {
		postShowActivationTask?.cancel()
		postShowActivationTask = nil
		if actionMenuPanel.isKeyWindow || actionMenuPanel.isVisible {
			actionMenuWasKeyBeforeHide = true
		}
		actionMenuPanel.dismiss(from: self, deferEditorCleanupToParent: true)
		footerMenuPanel.dismiss(from: self)
		pendingAsyncResizeTarget = nil
		currentListLayoutKey = nil
		measuredListHeight = nil
		currentEstimatedListHeight = 0
		visibilityGeneration &+= 1
		let generation = visibilityGeneration
		isHideTeardownPending = true
		orderOut(nil)
		DispatchQueue.main.async { [weak self] in
			guard let self, self.visibilityGeneration == generation, !self.isVisible else { return }
			self.actionMenuPanel.clearFilterEditorNow()
			self.searchFieldEditor.clearSessionText()
			self.isHideTeardownPending = false
			onTeardownComplete?()
		}
	}

	/// Computes the panel origin horizontally centered on the screen containing
	/// the current mouse cursor, anchored near the upper third so expanding grows
	/// downward cleanly across multi-monitor setups.
	private func cursorScreenOrigin(for size: NSSize) -> NSPoint? {
		let mouseLocation = NSEvent.mouseLocation
		let targetScreen =
			NSScreen.screens.first(where: { NSMouseInRect(mouseLocation, $0.frame, false) })
			?? NSScreen.main
			?? NSScreen.screens.first
		guard let visibleFrame = targetScreen?.visibleFrame else {
			return nil
		}

		let x = visibleFrame.midX - (size.width / 2)
		let topY = visibleFrame.maxY - (visibleFrame.height * Self.topAnchorRatio)
		let y = max(visibleFrame.minY, topY - size.height)
		return NSPoint(x: round(x), y: round(y))
	}

	/// Updates internal layout metrics without issuing a `setFrame` transaction.
	private func updateLayoutMetrics(for viewState: ViewState, config: Config) {
		currentPanelWidth = CGFloat(config.panelWidth)
		currentTier = viewState.windowTier
		currentHasDetailPane = viewState.detailPane != nil
		currentResultCount = viewState.results.count

		let needsMeasuredList =
			viewState.windowTier == .expanded && viewState.detailPane == nil
			&& !viewState.results.isEmpty
		if needsMeasuredList {
			let chromeHeight =
				Self.searchBarHeight + Self.chromeDividerHeight + Self.footerBarHeight
			let minListHeight = ResultListMetrics.minimumPossibleHeight(
				rowCount: viewState.results.count,
				config: config
			)
			if chromeHeight + minListHeight >= Self.maxExpandedListHeight {
				// Row count alone guarantees clamping to `maxExpandedListHeight`; skip
				// allocating `ListLayoutKey` and scanning per-row estimated heights.
				currentListLayoutKey = nil
				measuredListHeight = nil
				currentEstimatedListHeight = Self.maxExpandedListHeight - chromeHeight
			} else if currentListLayoutKey?.matches(rows: viewState.results, config: config) != true {
				let nextKey = ListLayoutKey(rows: viewState.results, config: config)
				currentListLayoutKey = nextKey
				// Reuse a measurement SwiftUI already emitted for `nextKey` before
				// `updateLayoutMetrics` ran, since `.onGeometryChange` will not re-fire
				// when its value is unchanged.
				if let latest = latestReportedListMeasurement, latest.key == nextKey {
					measuredListHeight = latest.height
				} else {
					measuredListHeight = nil
				}
				currentEstimatedListHeight = ResultListMetrics.estimatedHeight(
					for: viewState.results,
					config: config
				)
			}
		} else if currentListLayoutKey != nil {
			currentListLayoutKey = nil
			measuredListHeight = nil
			currentEstimatedListHeight = 0
		}

		pendingAsyncResizeTarget = nil
	}

	private func syncActionMenu(for viewState: ViewState) {
		if viewState.visible && viewState.actionMenu.open {
			actionMenuPanel.present(menu: viewState.actionMenu, attachedTo: self)
		} else {
			let wasMenuKey = actionMenuPanel.isKeyWindow
			actionMenuPanel.dismiss(from: self)
			if wasMenuKey && viewState.visible {
				makeKeyAndOrderFront(nil)
			}
		}
	}

	/// Shows or hides the floating bottom-left footer app menu panel.
	func syncFooterMenu(open: Bool) {
		if open && controller.viewState.visible && controller.viewState.windowTier == .expanded {
			footerMenuPanel.present(attachedTo: self)
		} else {
			let wasMenuKey = footerMenuPanel.isKeyWindow
			footerMenuPanel.dismiss(from: self)
			if wasMenuKey && controller.viewState.visible {
				makeKeyAndOrderFront(nil)
			}
		}
	}

	/// Updates the panel size for `viewState` and `config` while preserving the
	/// top anchor and horizontal center, and synchronizes the floating child
	/// `ActionMenuPanel` without stretching the launcher panel itself.
	func applyLayout(for viewState: ViewState, config: Config) {
		updateLayoutMetrics(for: viewState, config: config)
		resizeKeepingTopCenterAnchor(to: resolvedPanelSize())
		syncActionMenu(for: viewState)
	}

	/// Refines panel height using the actual SwiftUI-measured list content height.
	func updateMeasuredListHeight(_ height: CGFloat, for key: ListLayoutKey) {
		latestReportedListMeasurement = (key: key, height: height)
		guard key == currentListLayoutKey else { return }
		guard measuredListHeight != height else { return }
		measuredListHeight = height
		scheduleResizeKeepingTopCenterAnchor(to: resolvedPanelSize())
	}

	/// Resizes the panel while keeping its top edge and horizontal midpoint fixed.
	func resizeKeepingTopCenterAnchor(to newSize: NSSize) {
		guard frame.size != newSize else { return }
		var next = frame
		let topY = next.maxY
		let midX = next.midX
		next.size = newSize
		next.origin.x = round(midX - (newSize.width / 2))
		next.origin.y = round(topY - newSize.height)
		setFrame(next, display: true)
		actionMenuPanel.reposition(relativeTo: self)
		footerMenuPanel.reposition(relativeTo: self)
	}

	private func resolvedPanelSize() -> NSSize {
		let width = currentPanelWidth
		switch currentTier {
		case .compact:
			return NSSize(width: width, height: Self.searchBarHeight)
		case .expanded:
			if currentHasDetailPane {
				return NSSize(width: width, height: Self.expandedSplitHeight)
			}
			let chromeHeight =
				Self.searchBarHeight + Self.chromeDividerHeight + Self.footerBarHeight
			let listHeight: CGFloat =
				if currentResultCount == 0 {
					Self.emptyListHeight
				} else {
					measuredListHeight ?? currentEstimatedListHeight
				}
			let desiredHeight = chromeHeight + listHeight

			let clampedHeight = min(
				Self.maxExpandedListHeight,
				max(Self.searchBarHeight, ceil(desiredHeight))
			)
			return NSSize(width: width, height: clampedHeight)
		}
	}

	/// Defers `setFrame` out of SwiftUI's `onGeometryChange` layout pass to avoid
	/// re-entrant AppKit window layout while coalescing multiple updates per turn.
	private func scheduleResizeKeepingTopCenterAnchor(to newSize: NSSize) {
		guard frame.size != newSize else {
			pendingAsyncResizeTarget = nil
			return
		}
		let shouldSchedule = pendingAsyncResizeTarget == nil
		pendingAsyncResizeTarget = newSize
		guard shouldSchedule else { return }
		DispatchQueue.main.async { [weak self] in
			guard let self, let target = self.pendingAsyncResizeTarget else { return }
			self.pendingAsyncResizeTarget = nil
			self.resizeKeepingTopCenterAnchor(to: target)
		}
	}

	/// Sizes and positions the panel on the cursor's screen in a single frame
	/// update, flushes SwiftUI drawing, and makes it key.
	func showOnCursorScreen(for viewState: ViewState, config: Config) {
		postShowActivationTask?.cancel()
		postShowActivationTask = nil
		visibilityGeneration &+= 1
		let generation = visibilityGeneration
		isHideTeardownPending = false
		searchFieldEditor.armKeyFocusActivationIfNeeded(force: actionMenuWasKeyBeforeHide)
		actionMenuWasKeyBeforeHide = false
		updateLayoutMetrics(for: viewState, config: config)
		let targetSize = resolvedPanelSize()
		if let targetOrigin = cursorScreenOrigin(for: targetSize) {
			let nextFrame = NSRect(origin: targetOrigin, size: targetSize)
			if frame != nextFrame {
				setFrame(nextFrame, display: false)
			}
		} else {
			if frame.size != targetSize {
				setContentSize(targetSize)
			}
			center()
		}
		// Flush pending SwiftUI layout/drawing before ordering front so the
		// panel does not briefly display its backing store from before `orderOut`.
		layoutIfNeeded()
		displayIfNeeded()
		makeKeyAndOrderFront(nil)
		syncActionMenu(for: viewState)
		postShowActivationTask = Task { @MainActor [weak self] in
			try? await Task.sleep(for: .milliseconds(15))
			guard let self, !Task.isCancelled, self.visibilityGeneration == generation else {
				return
			}
			self.searchFieldEditor.activateInputContextIfNeeded()
		}
	}

	private func installKeyMonitor() {
		keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
			guard let self else { return event }
			if self.footerMenuPanel.isKeyWindow {
				return self.handleFooterMenuKeyDown(event)
			}
			// Discard stray keystrokes delivered to our panel during the dismissal turn
			// before the deferred post-hide editor cleanup finishes.
			if event.window === self && !self.controller.viewState.visible {
				return nil
			}
			let activeWindow: NSWindow? =
				if self.isKeyWindow {
					self
				} else if self.actionMenuPanel.isKeyWindow {
					self.actionMenuPanel
				} else {
					nil
				}
			guard let activeWindow else { return event }
			if let editor = activeWindow.firstResponder as? NSTextView, editor.hasMarkedText() {
				return event
			}
			let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
			let chars = event.charactersIgnoringModifiers?.lowercased() ?? ""

			if flags == [.command], chars == "k" {
				self.controller.dispatch(.toggleActionMenu)
				return nil
			}
			if flags == [.control], chars == "n" {
				self.controller.dispatch(.navigate(delta: 1))
				return nil
			}
			if flags == [.control], chars == "p" {
				self.controller.dispatch(.navigate(delta: -1))
				return nil
			}
			if flags == [.command], chars == "," {
				self.controller.openSettings(group: nil)
				return nil
			}
			if flags == [.command], event.keyCode == 36 {
				self.controller.dispatch(
					.triggerAction(actionId: "path.reveal", nowSecs: LauncherController.nowSecs())
				)
				return nil
			}
			if flags == [.command, .shift], chars == "c" {
				self.triggerCopyShortcut()
				return nil
			}
			return event
		}
	}

	private func handleFooterMenuKeyDown(_ event: NSEvent) -> NSEvent? {
		let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
		let chars = event.charactersIgnoringModifiers?.lowercased() ?? ""

		if event.keyCode == 53 {
			controller.closeFooterMenu()
			return nil
		}
		if event.keyCode == 125 || (flags == [.control] && chars == "n") {
			footerMenuPanel.navigate(delta: 1)
			return nil
		}
		if event.keyCode == 126 || (flags == [.control] && chars == "p") {
			footerMenuPanel.navigate(delta: -1)
			return nil
		}
		if event.keyCode == 36 || event.keyCode == 76 {
			footerMenuPanel.confirmSelection()
			return nil
		}
		if flags == [.command], chars == "," {
			controller.triggerFooterMenuItem(.settings)
			return nil
		}
		if flags == [.command], chars == "k" {
			controller.closeFooterMenu()
			controller.dispatch(.toggleActionMenu)
			return nil
		}
		return event
	}

	private func triggerCopyShortcut() {
		let now = LauncherController.nowSecs()
		let view = controller.viewState
		guard let idx = view.selectedIndex.map(Int.init), view.results.indices.contains(idx) else {
			return
		}
		switch view.results[idx].kind {
		case .app, .file, .disk:
			controller.dispatch(.triggerAction(actionId: "path.copy", nowSecs: now))
		case .window:
			controller.dispatch(.triggerAction(actionId: "item.copy_title", nowSecs: now))
		case .dictionaryEntry:
			controller.dispatch(.triggerAction(actionId: "dict.copy_headword", nowSecs: now))
		case .calculator:
			controller.dispatch(.triggerAction(actionId: "calc.copy_value", nowSecs: now))
		case .systemSetting:
			controller.dispatch(.triggerAction(actionId: "url.copy", nowSecs: now))
		case .command:
			break
		}
	}
}
