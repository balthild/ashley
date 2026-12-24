import AppKit
import AshleyBridge
import Foundation
import Observation

/// Thin `@MainActor` coordinator bridging `LauncherSession` (Rust state machine)
/// to native AppKit/SwiftUI views and `ashley-platform` background adapters.
///
/// Owns no ranking, prefix parsing, or action rules: it forwards `InputEvent`s
/// to Rust, publishes the resulting `ViewState`, and executes returned `Effect`s.
@MainActor
@Observable
final class LauncherController {
	private let session: LauncherSession

	private(set) var viewState: ViewState
	private(set) var config: Config
	private(set) var accessibilityTrusted: Bool

	private var fileSearchTask: Task<Void, Never>?
	private var dictLookupTask: Task<Void, Never>?
	private var refreshAppsTask: Task<Void, Never>?
	private var refreshWindowsTask: Task<Void, Never>?

	var onPanelVisibilityChange: ((Bool) -> Void)?
	var onPanelLayoutChange: ((ViewState, Config) -> Void)?
	var onMeasuredListHeightChange: ((CGFloat, ListLayoutKey) -> Void)?
	var onHotkeyChange: ((String) -> Void)?
	var onSettingsVisibilityChange: ((Bool) -> Void)?

	init(session: LauncherSession = LauncherSession.openPersisted()) {
		self.session = session
		self.viewState = session.viewState()
		self.config = session.config()
		self.accessibilityTrusted = platformIsAccessibilityTrusted()
	}

	/// Current Unix timestamp in seconds for deterministic Rust frecency updates.
	static func nowSecs() -> UInt64 {
		UInt64(max(0, Date().timeIntervalSince1970))
	}

	/// Performs initial discovery of installed applications, open windows, and input sources.
	func bootstrapIndex() {
		refreshInputSources()
		refreshApps()
		refreshWindows()
	}

	/// Refreshes the list of enabled macOS keyboard input sources for Settings.
	func refreshInputSources() {
		dispatch(.inputSourcesUpdated(sources: platformListInputSources()))
	}

	/// Shows the launcher panel and refreshes live open windows.
	func showPanel() {
		accessibilityTrusted = platformIsAccessibilityTrusted()
		refreshWindows()
		dispatch(
			.panelShown(
				nowSecs: Self.nowSecs(),
				currentInputSource: platformCurrentInputSource()
			)
		)
		onPanelVisibilityChange?(true)
	}

	/// Hides the launcher panel and updates Rust state.
	func hidePanel() {
		cancelAsyncQueries()
		dispatch(.panelHidden)
		onPanelVisibilityChange?(false)
	}

	/// Toggles panel visibility (bound to the global hotkey).
	func togglePanel() {
		if viewState.visible {
			hidePanel()
		} else {
			showPanel()
		}
	}

	/// Prompts macOS for Accessibility permission and refreshes trust state.
	func requestAccessibilityPermission() {
		accessibilityTrusted = platformRequestAccessibilityPermission()
		if accessibilityTrusted {
			refreshWindows()
		}
	}

	/// Reports measured vertical height of `ResultListView` content so the panel
	/// can size to fit short result sets up to its maximum height cap.
	func reportListContentHeight(_ height: CGFloat, key: ListLayoutKey) {
		onMeasuredListHeightChange?(height, key)
	}

	/// Sends one `InputEvent` to `LauncherSession` and executes all emitted `Effect`s.
	func dispatch(_ event: InputEvent) {
		let previousSettingsOpen = viewState.settingsOpen

		let output = session.step(event: event)
		self.viewState = output.view
		self.config = session.config()

		onPanelLayoutChange?(output.view, self.config)
		if output.view.settingsOpen != previousSettingsOpen {
			onSettingsVisibilityChange?(output.view.settingsOpen)
		}

		for effect in output.effects {
			handleEffect(effect)
		}
	}

	private func handleEffect(_ effect: Effect) {
		switch effect {
		case .hidePanel:
			cancelAsyncQueries()
			onPanelVisibilityChange?(false)

		case .openSettingsWindow:
			onSettingsVisibilityChange?(true)

		case .closeSettingsWindow:
			onSettingsVisibilityChange?(false)

		case .refreshIndex:
			refreshApps()
			refreshWindows()

		case .persistConfig(let updated):
			let previousHotkey = config.hotkey
			self.config = updated
			if updated.hotkey != previousHotkey {
				onHotkeyChange?(updated.hotkey)
			}
			Task.detached(priority: .utility) {
				try? platformSaveConfig(config: updated)
			}

		case .persistFrecency:
			let session = self.session
			Task.detached(priority: .utility) {
				try? session.saveFrecency()
			}

		case .persistHistory:
			let session = self.session
			Task.detached(priority: .utility) {
				try? session.saveHistory()
			}

		case .searchFiles(let requestId, let query, let paths, let excludedPaths, let limit):
			fileSearchTask?.cancel()
			fileSearchTask = Task { @MainActor [weak self] in
				try? await Task.sleep(for: .milliseconds(70))
				guard !Task.isCancelled else { return }
				let items = await Task.detached(priority: .userInitiated) {
					platformSearchFiles(
						query: query,
						paths: paths,
						excludedPaths: excludedPaths,
						limit: limit
					)
				}.value
				guard !Task.isCancelled else { return }
				self?.dispatch(
					.fileSearchResults(
						requestId: requestId,
						items: items,
						nowSecs: Self.nowSecs()
					)
				)
			}

		case .queryDictionary(let requestId, let query, let limit):
			dictLookupTask?.cancel()
			dictLookupTask = Task { @MainActor [weak self] in
				try? await Task.sleep(for: .milliseconds(70))
				guard !Task.isCancelled else { return }
				let result: Result<[DictEntry], Error> = await Task.detached(priority: .userInitiated) {
					Result { try platformLookupDictionary(query: query, limit: limit) }
				}.value
				guard !Task.isCancelled else { return }
				switch result {
				case .success(let entries):
					self?.dispatch(
						.dictionaryResults(requestId: requestId, entries: entries, error: nil)
					)
				case .failure(let error):
					self?.dispatch(
						.dictionaryResults(
							requestId: requestId,
							entries: [],
							error: error.localizedDescription
						)
					)
				}
			}

		case .focusWindow(_, let pid):
			do {
				try platformExecuteEffect(effect: effect)
			} catch PlatformError.AccessibilityRequired {
				accessibilityTrusted = platformRequestAccessibilityPermission()
				NSRunningApplication(processIdentifier: pid_t(pid))?.activate()
			} catch {
				NSRunningApplication(processIdentifier: pid_t(pid))?.activate()
			}

		case .launchApp, .openFile, .revealFile, .copyText, .selectInputSource, .restoreInputSource:
			do {
				try platformExecuteEffect(effect: effect)
			} catch {
				// Keep panel interactions non-blocking if an external command fails.
			}
		}
	}

	private func refreshApps() {
		refreshAppsTask?.cancel()
		refreshAppsTask = Task { @MainActor [weak self] in
			let items = await Task.detached(priority: .utility) {
				platformDiscoverApps()
			}.value
			guard !Task.isCancelled else { return }
			self?.dispatch(.appsUpdated(items: items, nowSecs: Self.nowSecs()))
		}
	}

	private func refreshWindows() {
		refreshWindowsTask?.cancel()
		refreshWindowsTask = Task { @MainActor [weak self] in
			let items = await Task.detached(priority: .userInitiated) {
				platformEnumerateWindows()
			}.value
			guard !Task.isCancelled else { return }
			self?.dispatch(.windowsUpdated(items: items, nowSecs: Self.nowSecs()))
		}
	}

	private func cancelAsyncQueries() {
		fileSearchTask?.cancel()
		fileSearchTask = nil
		dictLookupTask?.cancel()
		dictLookupTask = nil
	}
}
