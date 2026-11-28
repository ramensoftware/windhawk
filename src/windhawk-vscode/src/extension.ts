import * as crypto from 'crypto';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as vscode from 'vscode';
import * as i18n from 'vscode-nls-i18n';
import config from './config';
import {
	AppSettings,
	AppUISettings,
	AsyncOperation,
	CaptureHotkeyResult,
	CompileInstalledModResult,
	CompilerError,
	CompilerKilled,
	CoreDllError,
	createWindhawkCore,
	ImportUserDataProgress,
	ImportUserDataResult,
	InitialSettings,
	InstallModResult,
	InstalledModListEntry,
	MAX_ARCHIVE_BYTES,
	ModConfig,
	ModMetadata,
	ParsedModSource,
	WindhawkCore
} from './coreClient';
import { vsCodeLogger } from './extensionLogger';
import { WindhawkLogOutput } from './logOutputChannel';
import { characterColumn, findSourceLocations, renameStdinLocations } from './utils/compilerOutput';
import { currentUserFromCoreInfo, userSidFromEnv } from './utils/currentUser';
import EditorWorkspaceUtils from './utils/editorWorkspaceUtils';
import { generatePchHeader } from './utils/pchHeader';
import * as webviewIPC from './webviewIPC';
import {
	EXTERNAL_MOD_PREFIX,
	WEBVIEW_IPC_CONTRACT_VERSION,
	isExternalModId,
	CancelCompileModData,
	CancelInstallModData,
	CurrentUser,
	CompileEditedModData,
	CompileModData,
	CompileModReplyData,
	DeleteModData,
	DeleteModUserConfigData,
	DeleteModUserConfigReplyData,
	DevActionReplyData,
	EditModData,
	EnableEditedModData,
	EnableEditedModLoggingData,
	EnableModData,
	EnableModReplyData,
	ExitEditorModeData,
	ExportUserDataData,
	ExportUserDataReplyData,
	ForkModData,
	GetAppSettingsReplyData,
	GetFeaturedModsReplyData,
	GetInstalledModsReplyData,
	GetModReviewVotesData,
	GetModReviewVotesReplyData,
	GetModConfigData,
	GetModDynamicSelectOptionsData,
	GetModDynamicSelectOptionsReplyData,
	GetModSettingsData,
	GetModSettingsReplyData,
	GetModSourceDataData,
	GetModVersionsData,
	GetModVersionsReplyData,
	GetRepositoryModSourceDataData,
	GetRepositoryModsReplyData,
	ImportUserDataData,
	ImportUserDataReplyData,
	InspectUserDataData,
	InspectUserDataReplyData,
	InstallModData,
	InstallModReplyData,
	CaptureHotkeyReplyData,
	InstalledModProfileFields,
	ListFontFamiliesReplyData,
	PickFilePathData,
	PickFilePathReplyData,
	RetractModReviewVoteData,
	RetractModReviewVoteReplyData,
	SetModSettingsData,
	SetModUserScopeData,
	SetModUserScopeReplyData,
	StartUpdateReplyData,
	UpdateAppSettingsData,
	UpdateInstalledModsDetailsData,
	UpdateModConfigData,
	UpdateModRatingData,
	VoteModReviewData,
	VoteModReviewReplyData,
	WireError
} from './webviewIPCMessages';

type AppUtils = {
	core: WindhawkCore,
	editorWorkspace: EditorWorkspaceUtils,
};

// Set to a local folder to use a dev environment.
// Set to null to use the 'webview' folder.
const baseDebugReactUiPath: string | null = config.debug.reactProjectBuildPath;

// Raw installed-Windhawk version string; the core session coerces it where
// comparisons are needed and builds the repository User-Agent from it.
const rawWindhawkVersion: string | null =
	vscode.extensions.getExtension('m417z.windhawk')?.packageJSON.version ?? null;

let windhawkLogOutput: WindhawkLogOutput | null = null;
let windhawkCompilerOutput: vscode.OutputChannel | null = null;

// The compiler-output channel's own language, so that its links can be provided
// for it alone.
const compilerOutputLanguageId = 'windhawk-compiler-output';

export function activate(context: vscode.ExtensionContext) {
	if (!config.debug.disableEnvVarCheck && !process.env['WINDHAWK_UI_PATH']) {
		vscode.window.showErrorMessage('Windhawk: Unsupported environment, perhaps VSCode was launched directly');
		return;
	}

	try {
		i18n.init(context.extensionPath);

		windhawkLogOutput = new WindhawkLogOutput(path.join(context.extensionPath, 'files', 'DbgViewMini.exe'));
		windhawkCompilerOutput = vscode.window.createOutputChannel('Windhawk Compiler', compilerOutputLanguageId);

		// The log output holds a spawned DbgViewMini.exe, which Windows keeps
		// running after the extension host exits unless it's killed on teardown.
		// It also owns the DBWIN monitor objects while it runs, so an orphan
		// blocks any other debug-output capture on the machine.
		context.subscriptions.push(windhawkLogOutput, windhawkCompilerOutput);

		// vscode.env.appRoot returns <vscode_dir>\resources\app; the Windhawk app root
		// is three levels up. Overridable for extension development via config.debug.
		const appRoot = config.debug.appRootPath
			?? path.dirname(path.dirname(path.dirname(vscode.env.appRoot)));
		const core = createWindhawkCore({
			appRoot,
			windhawkVersion: rawWindhawkVersion,
			userSid: userSidFromEnv(process.env),
			logger: vsCodeLogger,
		});
		const utils: AppUtils = {
			core,
			editorWorkspace: new EditorWorkspaceUtils(),
		};

		const sidebarWebviewViewProvider = new WindhawkViewProvider(context.extensionUri, context.extensionPath, utils);

		context.subscriptions.push(
			vscode.languages.registerDocumentLinkProvider({ language: compilerOutputLanguageId }, {
				provideDocumentLinks: document => provideCompilerOutputLinks(document, utils.editorWorkspace),
				resolveDocumentLink: resolveCompilerOutputLink
			})
		);

		context.subscriptions.push(
			vscode.window.registerWebviewViewProvider(WindhawkViewProvider.viewType, sidebarWebviewViewProvider, {
				webviewOptions: {
					retainContextWhenHidden: true
				}
			})
		);

		context.subscriptions.push(
			vscode.workspace.onDidChangeTextDocument(({ contentChanges, document }) => {
				if (contentChanges.length > 0) {
					sidebarWebviewViewProvider.fileWasModified(document);
				}
			})
		);

		context.subscriptions.push(
			vscode.window.onDidChangeWindowState(({ focused }) => {
				if (focused) {
					sidebarWebviewViewProvider.reloadEditedModDetails();
					WindhawkPanel.reloadInstalledMods();
				}
			})
		);

		const onEnterEditorMode = (modId: string, modWasModified = false) => {
			return sidebarWebviewViewProvider.setEditedMod(modId, modWasModified);
		};

		const onAppSettingsUpdated = () => {
			return sidebarWebviewViewProvider.appSettingsUpdated();
		};

		const onModConfigChanged = (modId: string) => {
			return sidebarWebviewViewProvider.modConfigChanged(modId);
		};

		context.subscriptions.push(
			vscode.commands.registerCommand('windhawk.start', (options?: WindhawkPanelOptions) => {
				WindhawkPanel.createOrShow(context.extensionUri, context.extensionPath, utils, {
					onEnterEditorMode,
					onAppSettingsUpdated,
					onModConfigChanged
				}, {
					title: '',
					...options
				});
			}),
			vscode.commands.registerCommand('windhawk.compileMod', () => {
				sidebarWebviewViewProvider.compileMod();
			}),
			vscode.commands.registerCommand('windhawk.generatePch', () => {
				try {
					utils.editorWorkspace.writePchHeader(generatePchHeader(readModSource(utils.editorWorkspace)));
					vscode.window.showInformationMessage(
						'Generated windhawk_pch.h. It will be used the next time the mod is compiled.'
					);
				} catch (e) {
					reportException(e);
				}
			}),
			vscode.commands.registerCommand('windhawk.deletePch', () => {
				try {
					const deleted = utils.editorWorkspace.deletePchFiles();
					vscode.window.showInformationMessage(deleted
						? 'Deleted windhawk_pch.h. The mod will be compiled without a precompiled header.'
						: 'There is no windhawk_pch.h to delete.');
				} catch (e) {
					reportException(e);
				}
			}),
		);

		utils.editorWorkspace.restoreEditorMode().then(async ({ modId, modWasModified }) => {
			if (modId) {
				await sidebarWebviewViewProvider.setEditedMod(modId, !!modWasModified);
			}
		}).catch(e => reportException(e));

		utils.core.getProfileWatchInfo().then(({ filePath }) => {
			const onUserProfileModified = async () => {
				const { mtimeMs } = fs.statSync(filePath);
				const { lastModifiedByUserMtimeMs } = await utils.core.getProfileWatchInfo();
				if (mtimeMs !== lastModifiedByUserMtimeMs) {
					WindhawkPanel.userProfileChanged();
				}
			};

			const userProfileWatcher = vscode.workspace.createFileSystemWatcher(
				new vscode.RelativePattern(vscode.Uri.file(filePath), '*'));
			userProfileWatcher.onDidCreate(onUserProfileModified);
			userProfileWatcher.onDidChange(onUserProfileModified);
			context.subscriptions.push(userProfileWatcher);
		}).catch(e => reportException(e));
	} catch (e) {
		reportException(e);
	}
}

type WindhawkPanelCallbacks = {
	onEnterEditorMode: (modId: string, modWasModified: boolean) => Promise<void>,
	onAppSettingsUpdated: () => Promise<void>,
	onModConfigChanged: (modId: string) => Promise<void>
};

type WindhawkPanelParams = {
	previewModId?: string
};

type WindhawkPanelOptions = {
	title: string,
	createColumn?: vscode.ViewColumn,
	params?: WindhawkPanelParams
};

/**
 * Manages Windhawk webview panels.
 */
class WindhawkPanel {
	/**
	 * Track the currently panel. Only allow a single panel to exist at a time.
	 */
	public static currentPanel: WindhawkPanel | undefined;

	public static readonly viewType = 'windhawk';

	private readonly _panel: vscode.WebviewPanel;
	private readonly _extensionUri: vscode.Uri;
	private readonly _extensionPath: string;
	private readonly _utils: AppUtils;
	private readonly _callbacks: WindhawkPanelCallbacks;
	private _disposables: vscode.Disposable[] = [];
	private _disposed = false;
	private _language = 'en';
	private _checkForUpdates = true;
	private _alwaysCompileModsLocally = false;
	private _currentUpdateOp: AsyncOperation<void> | null = null;
	private _currentImportOp: AsyncOperation<ImportUserDataResult> | null = null;
	// The hotkey capture in flight: one at a time, like the update, since the core
	// ends the running one when another starts.
	private _currentHotkeyCaptureOp: AsyncOperation<CaptureHotkeyResult> | null = null;
	// The in-flight installMod / compileMod operations, keyed by the mod each was
	// started for. Unlike the update and the import there can be several at once -
	// one per mod card - so a cancel names the mod it means and these are maps, not
	// single slots. An entry lives only while its operation runs.
	private _currentInstallOps = new Map<string, AsyncOperation<InstallModResult>>();
	private _currentCompileOps = new Map<string, AsyncOperation<CompileInstalledModResult>>();

	public static createOrShow(
		extensionUri: vscode.Uri,
		extensionPath: string,
		utils: AppUtils,
		callbacks: WindhawkPanelCallbacks,
		options: WindhawkPanelOptions
	) {
		const column = vscode.window.activeTextEditor
			? vscode.window.activeTextEditor.viewColumn
			: undefined;

		// If we already have a panel, refresh and show it.
		if (WindhawkPanel.currentPanel) {
			WindhawkPanel.currentPanel.refresh(options.title, options.params);
			WindhawkPanel.currentPanel._panel.reveal();
			return;
		}

		// Otherwise, create a new panel.
		const localResourceRoots = [vscode.Uri.joinPath(extensionUri, 'webview')];
		if (baseDebugReactUiPath) {
			localResourceRoots.push(vscode.Uri.file(baseDebugReactUiPath));
		}

		const panel = vscode.window.createWebviewPanel(
			WindhawkPanel.viewType,
			options.title,
			options.createColumn || column || vscode.ViewColumn.One,
			{
				// Enable javascript in the webview.
				enableScripts: true,

				// And restrict the webview to only loading content from our extension's `webview` directory.
				localResourceRoots,

				// Retain the webview content when the panel is hidden.
				retainContextWhenHidden: true
			}
		);

		// Until the constructor returns, this panel is held by nothing: `currentPanel`
		// is unassigned and its `onDidDispose` is unregistered. Reading the webview
		// template can throw, so close the panel before letting the failure out -
		// otherwise it stays on screen as an untitled tab that no later
		// `windhawk.start` can find, and each retry adds another.
		try {
			WindhawkPanel.currentPanel = new WindhawkPanel(panel, extensionUri, extensionPath, utils, callbacks, options.params);
		} catch (e) {
			panel.dispose();
			throw e;
		}
	}

	public static refreshIfExists(title: string, params?: WindhawkPanelParams) {
		WindhawkPanel.currentPanel?.refresh(title, params);
	}

	private constructor(
		panel: vscode.WebviewPanel,
		extensionUri: vscode.Uri,
		extensionPath: string,
		utils: AppUtils,
		callbacks: WindhawkPanelCallbacks,
		params?: WindhawkPanelParams
	) {
		this._panel = panel;
		this._extensionUri = extensionUri;
		this._extensionPath = extensionPath;
		this._utils = utils;
		this._callbacks = callbacks;

		// Set the webview initial html content and icon.
		this._panel.webview.html = this._getHtmlForWebview(this._panel.webview, params);
		this._panel.iconPath = {
			light: vscode.Uri.joinPath(extensionUri, 'assets', 'tab-icon-black.svg'),
			dark: vscode.Uri.joinPath(extensionUri, 'assets', 'tab-icon-white.svg')
		};

		// Listen for when the panel is disposed.
		// This happens when the user closes the panel or when the panel is closed programmatically.
		this._panel.onDidDispose(() => this.dispose(), null, this._disposables);

		// Handle messages from the webview.
		this._panel.webview.onDidReceiveMessage(
			message => this._handleMessage(message),
			null,
			this._disposables
		);
	}

	public refresh(title: string, params?: WindhawkPanelParams) {
		this._panel.title = title;

		// To refresh, first clear the html.
		this._panel.webview.html = '';
		this._panel.webview.html = this._getHtmlForWebview(this._panel.webview, params);
	}

	// The listing the panel shows is the machine's, which another Windhawk process
	// can install into, remove from or configure; the webview reads it again when
	// asked. No panel, nothing to ask.
	public static reloadInstalledMods() {
		webviewIPC.reloadInstalledMods(WindhawkPanel.currentPanel?._webview);
	}

	public static userProfileChanged() {
		// If we don't already have a panel, there's nothing to update.
		if (!WindhawkPanel.currentPanel) {
			return;
		}

		WindhawkPanel.currentPanel._userProfileChanged();
	}

	public dispose() {
		this._disposed = true;
		WindhawkPanel.currentPanel = undefined;

		// Clean up our resources.
		this._panel.dispose();

		while (this._disposables.length) {
			const x = this._disposables.pop();
			if (x) {
				x.dispose();
			}
		}
	}

	private get _webview(): vscode.Webview | undefined {
		return this._disposed ? undefined : this._panel.webview;
	}

	private _getHtmlForWebview(webview: vscode.Webview, params?: WindhawkPanelParams) {
		const csp = [
			`default-src 'none'`,
			`style-src 'unsafe-inline' ${webview.cspSource}`,
			`img-src ${webview.cspSource} https://i.imgur.com https://raw.githubusercontent.com https://mods.windhawk.net`,
			// Monaco's editor worker. The webview serves its resources cross-origin,
			// so the loader wraps the worker in a blob; the bundle being ESM, that
			// blob is a module script, which is fetched under script-src rather than
			// worker-src. Both directives need blob: for the worker to start.
			`script-src ${webview.cspSource} blob:`,
			`worker-src ${webview.cspSource} blob:`,
			`connect-src ${webview.cspSource} https://mods.windhawk.net https://update.windhawk.net https://ramensoftware.com`,
			`font-src ${webview.cspSource}`
		];

		return getHtmlForWebview(webview, this._extensionUri, csp, 'panel', params);
	}

	private async _getAppUISettings(appSettings: AppSettings): Promise<AppUISettings> {
		let updateIsAvailable = false;
		let updateIsAvailableBleedingEdge = false;
		if (!appSettings.disableUpdateCheck) {
			try {
				const updateStatus = await this._utils.core.getAppUpdateStatus();
				updateIsAvailable = updateStatus.updateAvailable;
				updateIsAvailableBleedingEdge = updateStatus.updateAvailableBleedingEdge;
			} catch (e) {
				reportException(e);
			}
		}

		return {
			language: appSettings.language,
			devModeOptOut: appSettings.devModeOptOut,
			loggingEnabled: (
				appSettings.loggingVerbosity > 0 ||
				appSettings.engine.loggingVerbosity > 0
			),
			updateIsAvailable,
			updateIsAvailableBleedingEdge,
			safeMode: appSettings.safeMode,
			showExternalMods: appSettings.showExternalMods
		};
	}

	// Re-read the app settings and announce them: refresh the values cached off them,
	// push the recomputed appUISettings to the webview (the language it translates
	// through, and the app-level indicators), and let the sidebar refresh. Called
	// after this panel's own write (updateAppSettings), and for a write it did not
	// drive - a user-data import applies the archive's app settings inside the core,
	// after which the app would otherwise keep showing the old ones until a reload.
	//
	// The tray is not poked here: which action a change calls for is the caller's to
	// decide (updateAppSettings from the intents it was handed, the import from its
	// own summary).
	private async _announceAppSettings() {
		const appSettings = await this._utils.core.getAppSettings();
		this._language = appSettings.language;
		this._checkForUpdates = !appSettings.disableUpdateCheck;
		this._alwaysCompileModsLocally = appSettings.alwaysCompileModsLocally;

		webviewIPC.setNewAppSettings(this._webview, {
			appUISettings: await this._getAppUISettings(appSettings)
		});

		await this._callbacks.onAppSettingsUpdated();
	}

	private async _userProfileChanged() {
		try {
			// First, recalculate UI settings, since the update availability value
			// depends on the user profile.
			const appSettings = await this._utils.core.getAppSettings();
			this._language = appSettings.language;
			this._checkForUpdates = !appSettings.disableUpdateCheck;
			this._alwaysCompileModsLocally = appSettings.alwaysCompileModsLocally;

			webviewIPC.setNewAppSettings(this._webview, {
				appUISettings: await this._getAppUISettings(appSettings)
			});

			// Next, recalculate mod values which depend on the user profile.
			// No profile sync here: this runs in reaction to a profile change,
			// and the previous implementation performed no writes either.
			const { mods, loadErrors } = await this._utils.core.listInstalledMods({
				language: this._language,
				checkForUpdates: this._checkForUpdates,
				syncProfile: false,
			});
			for (const { modId, error } of loadErrors) {
				vscode.window.showErrorMessage(`Failed to load mod ${modId}: ${error}`);
			}

			const details: UpdateInstalledModsDetailsData['details'] = {};
			for (const [modId, entry] of Object.entries(mods)) {
				details[modId] = {
					latestVersion: entry.latestVersion,
					// The mod's own terms of the update rule, off the source and the
					// config tree that own them rather than off the profile's mirror
					// of either. This is the message that fires when ANOTHER process
					// has been at the mod - the only one carrying a config write made
					// in one, and the only word the webview gets of an install or a
					// recompile run in one - so a consumer telling a refused offer
					// from a standing one, or a mod that has moved to the offered
					// version from one still behind it, has all three terms here.
					installedVersion: entry.metadata?.version ?? null,
					updatesDisabledForVersion:
						entry.config?.updatesDisabledForVersion ?? '',
					// Not a term of the update rule, but the catalog sync or the
					// update check in another process is what nukes or restores a
					// mod, and the profile write behind this message is the only
					// news of it.
					nuked: entry.config?.nuked ?? '',
					userRating: entry.userRating,
					...externalModFields(entry)
				};
			}

			webviewIPC.updateInstalledModsDetails(this._webview, {
				details
			});
		} catch (e) {
			reportException(e);
		}
	}

	// The profile-held part of an installMod / compileMod reply, read for that mod
	// AFTER the operation: nothing the operation itself returns names these.
	//
	// A read that fails leaves the mod as one nothing is known about - but the
	// operation LANDED, so the reply still reports what it did, and says so with
	// the error beside it. The two fields are stand-ins there rather than answers,
	// and the webview reads the error as exactly that: without it, an invented
	// "unrated, nothing cached" would replace a rating that was really there and
	// stand until the next full listing.
	private async _installedModProfileFields(
		modId: string
	): Promise<InstalledModProfileFields & { error?: WireError }> {
		try {
			const entry = await this._utils.core.getInstalledModDetails({
				modId,
				language: this._language,
				checkForUpdates: this._checkForUpdates,
			});
			return {
				latestVersion: entry.latestVersion,
				userRating: entry.userRating,
				...externalModFields(entry)
			};
		} catch (e) {
			reportException(e);
			return {
				latestVersion: null,
				userRating: 0,
				error: {
					code: 'INTERNAL',
					message: e instanceof Error ? e.message : String(e)
				}
			};
		}
	}

	private readonly _handleMessageMap: Record<string, (message: any) => void | Promise<void>> = {
		getInitialAppSettings: async message => {
			let appUISettings: Partial<AppUISettings> = {};
			try {
				const appSettings = await this._utils.core.getAppSettings();
				this._language = appSettings.language;
				this._checkForUpdates = !appSettings.disableUpdateCheck;
				this._alwaysCompileModsLocally = appSettings.alwaysCompileModsLocally;

				appUISettings = await this._getAppUISettings(appSettings);
			} catch (e) {
				reportException(e);
			}

			// Absent when the core cannot say.
			let currentUser: CurrentUser | undefined;
			try {
				currentUser = currentUserFromCoreInfo(await this._utils.core.getCoreInfo());
			} catch (e) {
				reportException(e);
			}

			webviewIPC.getInitialAppSettingsReply(this._webview, message.messageId, {
				contractVersion: WEBVIEW_IPC_CONTRACT_VERSION,
				appUISettings,
				currentUser
			});
		},
		getInstalledMods: async message => {
			const installedMods: GetInstalledModsReplyData['installedMods'] = {};
			// Says the listing is short of the machine, so a reader that needs the
			// complete set of ids does not read the map as the answer. The native
			// notifications below are for the user; this is for the webview.
			let listingError: WireError | undefined;
			try {
				const { mods, loadErrors } = await this._utils.core.listInstalledMods({
					language: this._language,
					checkForUpdates: this._checkForUpdates,
					syncProfile: true,
				});
				for (const { modId, error } of loadErrors) {
					vscode.window.showErrorMessage(`Failed to load mod ${modId}: ${error}`);
				}
				if (loadErrors.length > 0) {
					listingError = {
						code: 'MODS_LOAD_FAILED',
						message: `${loadErrors.length} mod(s) could not be loaded. ` +
							loadErrors.map(({ modId, error }) =>
								error ? `${modId}: ${error}` : modId).join('; ')
					};
				}
				// The core entry IS this reply's entry - both carry the terms of the
				// update answer and neither the answer - so the whole thing rides
				// through, a field the core adds included.
				for (const [modId, entry] of Object.entries(mods)) {
					installedMods[modId] = entry;
				}
			} catch (e) {
				reportException(e);
				listingError = {
					code: 'INTERNAL',
					message: e instanceof Error ? e.message : String(e)
				};
			}

			webviewIPC.getInstalledModsReply(this._webview, message.messageId, {
				installedMods,
				...(listingError && { error: listingError })
			});
		},
		getFeaturedMods: async message => {
			let featuredMods: GetFeaturedModsReplyData['featuredMods'] = null;
			try {
				const { mods: repositoryMods } = await this._fetchRepositoryMods(this._language);
				// The core drops `featured` from an external entry; nothing unreviewed
				// is featured whatever the document says.
				featuredMods = Object.fromEntries(
					Object.entries(repositoryMods).filter(
						([k, v]) => v.featured && !isExternalModId(k)));
			} catch (e) {
				reportException(e);
			}

			webviewIPC.getFeaturedModsReply(this._webview, message.messageId, {
				featuredMods
			});
		},
		getRepositoryMods: async message => {
			let mods: GetRepositoryModsReplyData['mods'] = null;
			let externalCatalogError: string | undefined;
			try {
				const { mods: repositoryMods, externalCatalog } =
					await this._fetchRepositoryMods(this._language);
				if (externalCatalog && !externalCatalog.loaded) {
					externalCatalogError = externalCatalog.error ?? 'The external catalog did not load';
				}

				mods = {};
				for (const [modId, value] of Object.entries(repositoryMods)) {
					mods[modId] = {
						repository: value
					};
				}

				// Pure read: decorating the repository listing with installed
				// state must not write the profile.
				const { mods: installedMods, loadErrors } = await this._utils.core.listInstalledMods({
					language: this._language,
					checkForUpdates: this._checkForUpdates,
					syncProfile: false,
				});
				for (const { modId, error } of loadErrors) {
					vscode.window.showErrorMessage(`Failed to load mod ${modId}: ${error}`);
				}

				for (const [modId, entry] of Object.entries(installedMods)) {
					if (mods[modId]) {
						mods[modId].installed = {
							metadata: entry.metadata,
							config: entry.config,
							userRating: entry.userRating,
							// The version the machine last cached travels with the
							// mod it is about. It is already in hand here - this
							// listing is the installed one joined onto the catalog -
							// and the screen reading it would otherwise work the
							// update answer out against the CATALOG's version, a
							// different cache of the same fact, so one mod could
							// read two ways at once. An external mod's terms are
							// its revision and the offer cached for it.
							latestVersion: entry.latestVersion,
							...externalModFields(entry)
						};
					}
				}
			} catch (e) {
				reportException(e);
			}

			webviewIPC.getRepositoryModsReply(this._webview, message.messageId, {
				mods,
				...(externalCatalogError !== undefined && { externalCatalogError })
			});
		},
		getModSourceData: async message => {
			const data: GetModSourceDataData = message.data;

			let source: string | null = null;
			let metadata: ModMetadata | null = null;
			let readme: string | null = null;
			let initialSettings: InitialSettings | null = null;
			try {
				source = await this._utils.core.getModSource(data.modId);
				if (source) {
					const parsed = await this._utils.core.parseModSource(source, this._language);
					reportModSourceParseErrors(parsed);
					({ metadata, readme, initialSettings } = parsed);
				}
			} catch (e) {
				// The mod can be removed while a read of it is on its way (a resync
				// racing a delete), and the null source answers that.
				if (!(e instanceof CoreDllError && e.code === 'MOD_NOT_INSTALLED')) {
					reportException(e);
				}
			}

			webviewIPC.getModSourceDataReply(this._webview, message.messageId, {
				modId: data.modId,
				data: {
					source,
					metadata,
					readme,
					initialSettings
				}
			});
		},
		getRepositoryModSourceData: async message => {
			const data: GetRepositoryModSourceDataData = message.data;

			let source: string | null = null;
			let metadata: ModMetadata | null = null;
			let readme: string | null = null;
			let initialSettings: InitialSettings | null = null;
			let error: WireError | undefined;
			try {
				// CRLF normalization happens inside the core.
				source = await this._utils.core.fetchRepoModSource(data.modId, data.version, data.revision);
				if (source) {
					const parsed = await this._utils.core.parseModSource(source, this._language);
					reportModSourceParseErrors(parsed);
					({ metadata, readme, initialSettings } = parsed);
				}
			} catch (e) {
				reportException(e);
				error = {
					code: e instanceof CoreDllError ? e.code : 'INTERNAL',
					message: e instanceof Error ? e.message : String(e),
				};
			}

			webviewIPC.getRepositoryModSourceDataReply(this._webview, message.messageId, {
				modId: data.modId,
				version: data.version,
				data: {
					source,
					metadata,
					readme,
					initialSettings
				},
				...(error && { error })
			});
		},
		getModVersions: async message => {
			const data: GetModVersionsData = message.data;
			const { modId } = data;

			// An external mod has no versions to choose from, and the core refuses
			// to list them.
			let versions: GetModVersionsReplyData['versions'] = [];
			if (!isExternalModId(modId)) {
				try {
					versions = await this._utils.core.fetchModVersions(modId);
				} catch (e) {
					reportException(e);
				}
			}

			webviewIPC.getModVersionsReply(this._webview, message.messageId, {
				modId,
				versions
			});
		},
		getModSettings: async message => {
			const data: GetModSettingsData = message.data;

			let reply: GetModSettingsReplyData;
			try {
				const settings = await this._utils.core.getModSettings(data.modId);
				reply = { modId: data.modId, settings };
			} catch (e) {
				reportException(e);
				reply = {
					modId: data.modId,
					settings: {},
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.getModSettingsReply(this._webview, message.messageId, reply);
		},
		setModSettings: async message => {
			const data: SetModSettingsData = message.data;

			let succeeded = false;
			try {
				await this._utils.core.setModSettings(data.modId, data.settings);

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.setModSettingsReply(this._webview, message.messageId, {
				modId: data.modId,
				succeeded
			});
		},
		getModDynamicSelectOptions: async message => {
			const data: GetModDynamicSelectOptionsData = message.data;

			let options: GetModDynamicSelectOptionsReplyData['options'] = {};
			try {
				options = await this._utils.core.getModDynamicSelectOptions(data.modId);
			} catch (e) {
				reportException(e);
			}

			webviewIPC.getModDynamicSelectOptionsReply(this._webview, message.messageId, {
				modId: data.modId,
				options
			});
		},
		// The native Open picker behind a filePath or folderPath setting's Browse
		// button: a file input inside the webview yields no filesystem path, so the
		// host picks.
		pickFilePath: async message => {
			const data: PickFilePathData = message.data;

			let reply: PickFilePathReplyData;
			try {
				const uris = await vscode.window.showOpenDialog({
					canSelectMany: false,
					canSelectFiles: !data.folder,
					canSelectFolders: !!data.folder,
					openLabel: 'Select',
					// Start at the setting's current value where it exists; the dialog
					// opens where VSCode defaults to otherwise.
					defaultUri: pickerStartUri(data.currentPath),
				});
				reply = !uris || uris.length === 0
					// A dismissed dialog is a benign no-op.
					? { canceled: true }
					: { path: uris[0].fsPath };
			} catch (e) {
				reportException(e);
				reply = {};
			}

			webviewIPC.pickFilePathReply(this._webview, message.messageId, reply);
		},
		// The installed font families behind a fontFamily setting's completion,
		// enumerated by the core per request (milliseconds; the webview holds the
		// reply for the settings editor's lifetime). A listing that fails answers
		// an empty list, and the control takes free text.
		listFontFamilies: async message => {
			let reply: ListFontFamiliesReplyData;
			try {
				reply = { families: await this._utils.core.listFontFamilies() };
			} catch (e) {
				reportException(e);
				reply = { families: [] };
			}

			webviewIPC.listFontFamiliesReply(this._webview, message.messageId, reply);
		},
		// The hotkey capture behind a hotkey setting's badge: the core takes every
		// key ahead of Windows until a shortcut is pressed, another window comes to
		// the front, or 15 seconds pass; the held modifiers are pushed as events
		// along the way and the reply lands when the capture ends. A start the
		// core refuses - a windhawk-core.dll from before the command, a keyboard
		// hook that could not be installed - answers null with the error attached
		// rather than a notification: the webview flips to its manual editor on
		// it and says so itself, and the raw refusal is nothing to act on.
		captureHotkey: async message => {
			let reply: CaptureHotkeyReplyData;
			const captureOp = this._utils.core.captureHotkey({
				onModifiers: modifiers => {
					webviewIPC.hotkeyCaptureProgress(this._webview, { modifiers });
				},
			});
			this._currentHotkeyCaptureOp = captureOp;

			try {
				reply = await captureOp.result;
			} catch (e) {
				console.error(e);
				reply = {
					hotkey: null,
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			} finally {
				if (this._currentHotkeyCaptureOp === captureOp) {
					this._currentHotkeyCaptureOp = null;
				}
			}

			webviewIPC.captureHotkeyReply(this._webview, message.messageId, reply);
		},
		cancelCaptureHotkey: message => {
			let signaled = false;
			try {
				// cancel() of a finished (or never-started) capture is a harmless
				// no-op returning false, like cancelUpdate. The captureHotkey reply
				// still arrives, as canceled.
				if (this._currentHotkeyCaptureOp?.cancel()) {
					signaled = true;
				}
			} catch (e) {
				reportException(e);
			}

			webviewIPC.cancelCaptureHotkeyReply(this._webview, message.messageId, {
				signaled
			});
		},
		getModConfig: async message => {
			const data: GetModConfigData = message.data;

			let config: ModConfig | null = null;
			try {
				config = await this._utils.core.getModConfig(data.modId);
			} catch (e) {
				reportException(e);
			}

			webviewIPC.getModConfigReply(this._webview, message.messageId, {
				modId: data.modId,
				config
			});
		},
		updateModConfig: async message => {
			const data: UpdateModConfigData = message.data;

			let succeeded = false;
			try {
				await this._utils.core.updateModConfig(data.modId, data.config);

				webviewIPC.setNewModConfig(this._webview, {
					modId: data.modId,
					config: data.config
				});

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.updateModConfigReply(this._webview, message.messageId, {
				modId: data.modId,
				succeeded
			});

			if (succeeded) {
				void this._callbacks.onModConfigChanged(data.modId);
			}
		},
		// A scope switch can change every field the webview shows for the mod,
		// so the whole config the core answers with is both the reply and the
		// echo.
		setModUserScope: async message => {
			const data: SetModUserScopeData = message.data;

			let reply: SetModUserScopeReplyData;
			try {
				const config = await this._utils.core.setModUserScope(data.modId, data.active);
				webviewIPC.setNewModConfig(this._webview, { modId: data.modId, config });
				reply = { modId: data.modId, succeeded: true, config };
			} catch (e) {
				reportException(e);
				reply = {
					modId: data.modId,
					succeeded: false,
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.setModUserScopeReply(this._webview, message.messageId, reply);

			if (reply.succeeded) {
				void this._callbacks.onModConfigChanged(data.modId);
			}
		},
		deleteModUserConfig: async message => {
			const data: DeleteModUserConfigData = message.data;

			let reply: DeleteModUserConfigReplyData;
			try {
				const config = await this._utils.core.deleteModUserConfig(data.modId);
				webviewIPC.setNewModConfig(this._webview, { modId: data.modId, config });
				reply = { modId: data.modId, succeeded: true, config };
			} catch (e) {
				reportException(e);
				reply = {
					modId: data.modId,
					succeeded: false,
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.deleteModUserConfigReply(this._webview, message.messageId, reply);

			if (reply.succeeded) {
				void this._callbacks.onModConfigChanged(data.modId);
			}
		},
		installMod: async message => {
			const data: InstallModData = message.data;

			let installedModDetails: InstallModReplyData['installedModDetails'] = null;
			let readBackError: WireError | undefined;

			try {
				windhawkCompilerOutput?.clear();
				windhawkCompilerOutput?.hide();

				const modId = data.modId;
				const modSource = data.modSource;

				// A submission is stored under external@<id> and declares the bare
				// <id>. Any other id, local@ included, has to match exactly.
				const declaredId = isExternalModId(modId)
					? modId.slice(EXTERNAL_MOD_PREFIX.length)
					: modId;
				const metadata = await extractMetadataOrThrow(this._utils.core, modSource, this._language);
				if (!metadata.id) {
					throw new Error('Mod id must be specified in the source code');
				} else if (metadata.id !== declaredId) {
					throw new Error('Mod id specified in the source code doesn\'t match');
				}

				// The webview can name the other member of the mod's family and
				// nothing else, so it cannot drive any other rename through this.
				const replacesModId = data.replacesModId;
				if (replacesModId !== undefined && !isSameFamily(replacesModId, modId)) {
					throw new Error(`Mod ${replacesModId} is not of the family of ${modId}`);
				}

				const op = this._utils.core.installMod({
					storageId: modId,
					source: modSource,
					metadata,
					disabled: data.disabled,
					loggingEnabled: data.loggingEnabled,
					// No repository builds a submission.
					compileLocally: isExternalModId(modId) || this._alwaysCompileModsLocally,
					trackInProfile: true,
					renameFromStorageId: replacesModId,
				});

				// Track the operation for the duration of the install so
				// cancelInstallMod can find it, and drop it however it settles -
				// a completion, a failure, or the cancel itself.
				this._currentInstallOps.set(modId, op);
				let result: InstallModResult;
				try {
					result = await op.result;
				} finally {
					this._currentInstallOps.delete(modId);
				}

				// A successful compile may still have emitted warnings; reveal them
				// without stealing focus.
				if (appendCompilerWarnings(result.warnings)) {
					windhawkCompilerOutput?.show(true);
				}

				// The read-back error, where there was one, rides the REPLY rather
				// than the details it is about: `error` is the reply's standard
				// attachment, and the details stay the mod's own shape.
				const { error, ...profileFields } =
					await this._installedModProfileFields(modId);
				readBackError = error;
				installedModDetails = {
					metadata,
					config: result.config,
					...profileFields
				};
			} catch (e) {
				reportCompilerException(e, true);
			}

			webviewIPC.installModReply(this._webview, message.messageId, {
				modId: data.modId,
				installedModDetails,
				...(readBackError && { error: readBackError })
			});
		},
		cancelInstallMod: message => {
			const data: CancelInstallModData = message.data;

			let succeeded = false;
			try {
				// cancel() of a finished (or never-started) install is a harmless
				// no-op returning false, like cancelUpdate. The installMod reply
				// still arrives, from the operation's own rejection.
				if (this._currentInstallOps.get(data.modId)?.cancel()) {
					succeeded = true;
				}
			} catch (e) {
				reportException(e);
			}

			webviewIPC.cancelInstallModReply(this._webview, message.messageId, {
				modId: data.modId,
				succeeded
			});
		},
		compileMod: async message => {
			const data: CompileModData = message.data;

			let compiledModDetails: CompileModReplyData['compiledModDetails'] = null;
			let readBackError: WireError | undefined;

			try {
				windhawkCompilerOutput?.clear();
				windhawkCompilerOutput?.hide();

				const modId = data.modId;
				const modSource = await this._utils.core.getModSource(modId);

				const metadata = await extractMetadataOrThrow(this._utils.core, modSource, this._language);
				if (!metadata.id) {
					throw new Error('Mod id must be specified in the source code');
				} else if (metadata.id !== bareModId(modId)) {
					throw new Error('Mod id specified in the source code doesn\'t match');
				}

				const op = this._utils.core.compileInstalledMod({
					storageId: modId,
					source: modSource,
					metadata,
				});

				// Tracked for cancelCompileMod exactly as the install is, keyed by
				// the storage id the request named.
				this._currentCompileOps.set(modId, op);
				let result: CompileInstalledModResult;
				try {
					result = await op.result;
				} finally {
					this._currentCompileOps.delete(modId);
				}

				// A successful recompile may still have emitted warnings; reveal
				// them without stealing focus.
				if (appendCompilerWarnings(result.warnings)) {
					windhawkCompilerOutput?.show(true);
				}

				// As the install does it; see there.
				const { error, ...profileFields } =
					await this._installedModProfileFields(modId);
				readBackError = error;
				compiledModDetails = {
					metadata,
					config: result.config,
					...profileFields
				};
			} catch (e) {
				reportCompilerException(e, true);
			}

			webviewIPC.compileModReply(this._webview, message.messageId, {
				modId: data.modId,
				compiledModDetails,
				...(readBackError && { error: readBackError })
			});
		},
		cancelCompileMod: message => {
			const data: CancelCompileModData = message.data;

			let succeeded = false;
			try {
				// The recompile twin of cancelInstallMod; see there.
				if (this._currentCompileOps.get(data.modId)?.cancel()) {
					succeeded = true;
				}
			} catch (e) {
				reportException(e);
			}

			webviewIPC.cancelCompileModReply(this._webview, message.messageId, {
				modId: data.modId,
				succeeded
			});
		},
		enableMod: async message => {
			const data: EnableModData = message.data;

			let reply: EnableModReplyData;
			try {
				await this._utils.core.setModEnabled(data.modId, data.enable);
				reply = { modId: data.modId, enabled: data.enable, succeeded: true };
			} catch (e) {
				reportException(e);
				// The code goes with the failure: a MOD_NUKED refusal is how the
				// webview learns of a mod the catalog took off since it last read it.
				reply = {
					modId: data.modId,
					enabled: data.enable,
					succeeded: false,
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.enableModReply(this._webview, message.messageId, reply);

			if (reply.succeeded) {
				void this._callbacks.onModConfigChanged(data.modId);
			}
		},
		createNewMod: async message => {
			let reply: DevActionReplyData = {};
			try {
				const modSourcePath = path.join(this._extensionPath, 'files', 'mod_template.wh.cpp');
				let modSource = fs.readFileSync(modSourcePath, 'utf8');

				const metadata = await extractMetadataOrThrow(this._utils.core, modSource, this._language);
				if (!metadata.id) {
					throw new Error('Mod id must be specified in the source code');
				}

				let newModId = metadata.id;
				let localModId = 'local@' + newModId;
				if (await this._utils.core.doesModExist(localModId)) {
					let counter = 2;
					let modIdSuffix;
					for (; ;) {
						modIdSuffix = '-' + counter;
						newModId = metadata.id + modIdSuffix;
						localModId = 'local@' + newModId;

						const exists = await this._utils.core.doesModExist(localModId);
						if (!exists) {
							break;
						}

						counter++;
					}

					const modNameSuffix = ` (${counter})`;
					modSource = await this._utils.core.appendToModIdAndName(modSource, modIdSuffix, modNameSuffix);
				}

				const compileFlags = await this._utils.core.getCompileFlags();
				this._utils.editorWorkspace.initializeFromModSource(modSource, compileFlags);

				await this._callbacks.onEnterEditorMode(newModId, false);

				await this._utils.editorWorkspace.enterEditorMode(newModId);
			} catch (e) {
				reportException(e);
				reply = { error: { code: 'INTERNAL', message: e instanceof Error ? e.message : String(e) } };
			}

			webviewIPC.createNewModReply(this._webview, message.messageId, reply);
		},
		editMod: async message => {
			const data: EditModData = message.data;

			let reply: DevActionReplyData = {};
			try {
				const modSource = await this._utils.core.getModSource(data.modId);

				const metadata = await extractMetadataOrThrow(this._utils.core, modSource, this._language);
				if (!metadata.id) {
					throw new Error('Mod id must be specified in the source code');
				}

				const modSourceFromDrafts = this._utils.editorWorkspace.loadModFromDrafts(metadata.id);

				const compileFlags = await this._utils.core.getCompileFlags();
				this._utils.editorWorkspace.initializeFromModSource(modSource, compileFlags, modSourceFromDrafts);

				await this._callbacks.onEnterEditorMode(metadata.id, !!modSourceFromDrafts);

				await this._utils.editorWorkspace.enterEditorMode(metadata.id, !!modSourceFromDrafts);

				if (modSourceFromDrafts) {
					// Unlink only once editor mode is entered, since until then a failure
					// leaves the draft content with no path back to disk.
					this._utils.editorWorkspace.deleteModFromDrafts(metadata.id);
				}
			} catch (e) {
				reportException(e);
				reply = { error: { code: 'INTERNAL', message: e instanceof Error ? e.message : String(e) } };
			}

			webviewIPC.editModReply(this._webview, message.messageId, reply);
		},
		forkMod: async message => {
			const data: ForkModData = message.data;

			let reply: DevActionReplyData = {};
			try {
				let modSource = data.modSource || await this._utils.core.getModSource(data.modId);

				const metadata = await extractMetadataOrThrow(this._utils.core, modSource, this._language);
				if (!metadata.id) {
					throw new Error('Mod id must be specified in the source code');
				} else if (metadata.id !== bareModId(data.modId)) {
					throw new Error('Mod id specified in the source code doesn\'t match');
				}

				let modIdSuffix = '-fork';
				let forkModId = metadata.id + modIdSuffix;
				let localModId = 'local@' + forkModId;
				let modNameSuffix = ' - Fork';
				if (await this._utils.core.doesModExist(localModId)) {
					let counter = 2;
					for (; ;) {
						modIdSuffix = '-fork' + counter;
						forkModId = metadata.id + modIdSuffix;
						localModId = 'local@' + forkModId;

						const exists = await this._utils.core.doesModExist(localModId);
						if (!exists) {
							break;
						}

						counter++;
					}

					modNameSuffix = ` - Fork (${counter})`;
				}

				modSource = await this._utils.core.appendToModIdAndName(modSource, modIdSuffix, modNameSuffix);

				const compileFlags = await this._utils.core.getCompileFlags();
				this._utils.editorWorkspace.initializeFromModSource(modSource, compileFlags);

				await this._callbacks.onEnterEditorMode(forkModId, false);

				await this._utils.editorWorkspace.enterEditorMode(forkModId);
			} catch (e) {
				reportException(e);
				reply = { error: { code: 'INTERNAL', message: e instanceof Error ? e.message : String(e) } };
			}

			webviewIPC.forkModReply(this._webview, message.messageId, reply);
		},
		deleteMod: async message => {
			const data: DeleteModData = message.data;

			let succeeded = false;
			try {
				const modId: string = data.modId;

				await this._utils.core.removeMod(modId);

				if (modId.startsWith('local@')) {
					this._utils.editorWorkspace.deleteModFromDrafts(modId.replace(/^local@/, ''));
				}

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.deleteModReply(this._webview, message.messageId, {
				modId: data.modId,
				succeeded
			});
		},
		updateModRating: async message => {
			const data: UpdateModRatingData = message.data;

			let succeeded = false;

			try {
				await this._utils.core.setModRating(data.modId, data.rating);

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.updateModRatingReply(this._webview, message.messageId, {
				modId: data.modId,
				rating: data.rating,
				succeeded
			});
		},
		// The upvote behind a review or a reply: a profile write the core answers
		// with the mod's whole list of votes. The failure rides the reply as well
		// as the notification - a windhawk-core.dll from before the command
		// refuses it as unknown, and the webview reads the error as no voting.
		voteModReview: async message => {
			const data: VoteModReviewData = message.data;

			let reply: VoteModReviewReplyData;
			try {
				const votes = await this._utils.core.voteModReview(data.modId, data.reviewId);
				reply = { modId: data.modId, votes, succeeded: true };
			} catch (e) {
				reportException(e);
				reply = {
					modId: data.modId,
					votes: [],
					succeeded: false,
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.voteModReviewReply(this._webview, message.messageId, reply);
		},
		// The vote taken back: a profile write the core answers with the list
		// after it. On a failure the vote stands, and the error rides the reply
		// so the webview can say so - a windhawk-core.dll with the vote but not
		// the retraction refuses it as unknown.
		retractModReviewVote: async message => {
			const data: RetractModReviewVoteData = message.data;

			let reply: RetractModReviewVoteReplyData;
			try {
				const votes = await this._utils.core.retractModReviewVote(data.modId, data.reviewId);
				reply = { modId: data.modId, votes, succeeded: true };
			} catch (e) {
				reportException(e);
				reply = {
					modId: data.modId,
					votes: [],
					succeeded: false,
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.retractModReviewVoteReply(this._webview, message.messageId, reply);
		},
		getModReviewVotes: async message => {
			const data: GetModReviewVotesData = message.data;

			let reply: GetModReviewVotesReplyData;
			try {
				const votes = await this._utils.core.getModReviewVotes(data.modId);
				reply = { modId: data.modId, votes };
			} catch (e) {
				reportException(e);
				reply = {
					modId: data.modId,
					votes: [],
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.getModReviewVotesReply(this._webview, message.messageId, reply);
		},
		getAppSettings: async message => {
			let reply: GetAppSettingsReplyData;
			try {
				reply = { appSettings: await this._utils.core.getAppSettings() };
			} catch (e) {
				reportException(e);
				reply = {
					appSettings: {},
					error: {
						code: e instanceof CoreDllError ? e.code : 'INTERNAL',
						message: e instanceof Error ? e.message : String(e),
					},
				};
			}

			webviewIPC.getAppSettingsReply(this._webview, message.messageId, reply);
		},
		updateAppSettings: async message => {
			const data: UpdateAppSettingsData = message.data;

			let succeeded = false;
			try {
				const appSettings: Partial<AppSettings> = data.appSettings;

				const { requiresRestart } = await this._utils.core.applyAppSettings(appSettings);

				await this._announceAppSettings();

				if (requiresRestart) {
					await this._utils.core.notifyTray('restartBg');
					vscode.window.showInformationMessage('Windhawk was restarted');
				}

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.updateAppSettingsReply(this._webview, message.messageId, {
				appSettings: data.appSettings,
				succeeded
			});
		},
		// Running at startup is an option of the native app's: this panel offers
		// none, so the settings page leaves the row out and never sends
		// setRunAtStartup.
		getRunAtStartup: message => {
			webviewIPC.getRunAtStartupReply(this._webview, message.messageId, {
				available: false,
				enabled: false,
			});
		},
		showAdvancedDebugLogOutput: message => {
			try {
				windhawkLogOutput?.createOrShow();
			} catch (e) {
				reportException(e);
			}
		},
		startUpdate: async message => {
			let result: StartUpdateReplyData = { succeeded: true };

			const updateOp = this._utils.core.startUpdate({
				onProgress: (data) => {
					webviewIPC.updateDownloadProgress(this._webview, data);
				},
				onInstalling: () => {
					webviewIPC.updateInstalling(this._webview, {});
				}
			});
			this._currentUpdateOp = updateOp;

			try {
				await updateOp.result;
			} catch (e) {
				// A user-initiated cancel rejects with CANCELED: an acknowledged
				// outcome the update dialog already handled, not a failure to pop
				// an error notification for.
				if (!(e instanceof CoreDllError && e.code === 'CANCELED')) {
					reportException(e);
				}
				result = {
					succeeded: false,
					error: e instanceof Error ? e.message : String(e),
				};
			}

			webviewIPC.startUpdateReply(this._webview, message.messageId, result);
		},
		cancelUpdate: message => {
			let succeeded = false;
			try {
				// cancel() of a finished (or never-started) update is a
				// harmless no-op returning false, like the previous
				// cancelUpdate service call.
				if (this._currentUpdateOp?.cancel()) {
					succeeded = true;
				}
			} catch (e) {
				reportException(e);
			}

			webviewIPC.cancelUpdateReply(this._webview, message.messageId, {
				succeeded
			});
		},
		// User-data export: aggregate the selected data (the core), then save the
		// returned archive to a file the user chooses. The host owns the file I/O.
		exportUserData: async message => {
			const data: ExportUserDataData = message.data;

			let reply: ExportUserDataReplyData;
			try {
				const result = await this._utils.core.exportUserData({
					selection: data.selection,
					options: data.options,
				});

				const uri = await vscode.window.showSaveDialog({
					saveLabel: 'Export',
					// Seed a self-describing, chronologically-sorting default name under the
					// home directory (showSaveDialog couples the name with a folder).
					defaultUri: vscode.Uri.file(path.join(os.homedir(), defaultBackupFileName())),
					filters: { 'Windhawk user data': ['json'], 'All files': ['*'] },
				});
				if (!uri) {
					// A dismissed Save dialog is a benign no-op.
					reply = { succeeded: false, canceled: true };
				} else {
					fs.writeFileSync(uri.fsPath, result.archive);
					reply = { succeeded: true, summary: result.summary };
				}
			} catch (e) {
				reportException(e);
				reply = { succeeded: false };
			}

			webviewIPC.exportUserDataReply(this._webview, message.messageId, reply);
		},
		// User-data inspect: validate an archive and project its manifest (the parts
		// available to import). The webview either hands over the archive text it
		// holds, or leaves the pick to us: an Open dialog plus a read. The bytes are
		// echoed back either way, so a follow-up import needs no second read.
		inspectUserData: async message => {
			const data: InspectUserDataData = message.data;

			let reply: InspectUserDataReplyData;
			try {
				// null marks a dismissed Open dialog, which only the host-picked path
				// can produce.
				let archive: string | null | undefined = data.archive;
				if (archive === undefined) {
					const uris = await vscode.window.showOpenDialog({
						canSelectMany: false,
						openLabel: 'Import',
						filters: { 'Windhawk user data': ['json'], 'All files': ['*'] },
					});
					archive = !uris || uris.length === 0
						? null
						: readArchiveFile(uris[0].fsPath);
				}
				if (archive === null) {
					// A dismissed Open dialog is a benign no-op.
					reply = { succeeded: false, canceled: true };
				} else {
					const manifest = await this._utils.core.inspectUserData(archive);
					reply = { succeeded: true, manifest, archive };
				}
			} catch (e) {
				reportException(e);
				reply = { succeeded: false };
			}

			webviewIPC.inspectUserDataReply(this._webview, message.messageId, reply);
		},
		// User-data import: install the archive's mods and restore config/settings
		// and app settings, per the selection. Per-mod progress streams as events;
		// the terminal reply carries the outcome summary. Cancelable.
		importUserData: async message => {
			const data: ImportUserDataData = message.data;

			let reply: ImportUserDataReplyData;
			const importOp = this._utils.core.importUserData(
				{
					archive: data.archive,
					selection: data.selection,
					options: data.options,
				},
				{
					onProgress: progress => {
						webviewIPC.importUserDataProgress(this._webview, labelCompileTarget(progress));

						// The archive's app settings are on disk once the step reports
						// applied, so announce them from here rather than after the
						// import returns: they are applied BEFORE the mod loop, which
						// can run for minutes, and they stay applied even if a later
						// mod cancels the import. Fire-and-forget with its own catch -
						// this is a void event callback, and a failed announcement must
						// not fail the import that already applied them.
						if (progress.item === 'appSettings' && progress.status === 'applied') {
							this._announceAppSettings().catch(e => reportException(e));
						}
					},
				},
			);
			this._currentImportOp = importOp;

			try {
				const result = await importOp.result;

				// Restart the engine for the imported app settings, like saving advanced
				// app settings does (see the updateAppSettings handler). A tray failure
				// surfaces as succeeded:false, the same as there.
				if (result.summary.appSettings?.requiresRestart) {
					await this._utils.core.notifyTray('restartBg');
				}

				reply = { succeeded: true, summary: result.summary };
			} catch (e) {
				// A user-initiated cancel rejects with CANCELED: an acknowledged
				// outcome, not a failure to pop an error notification for (the
				// import dialog shows what completed before the cancel).
				if (!(e instanceof CoreDllError && e.code === 'CANCELED')) {
					reportException(e);
				}
				reply = { succeeded: false };
				// A missing-dev-tools fail-fast: surface its code so the webview raises
				// the install-dev-tools prompt (the native host attaches this already).
				if (e instanceof CoreDllError && e.code === 'DEV_TOOLS_MISSING') {
					reply.error = { code: e.code, message: e.message };
				}
			}

			webviewIPC.importUserDataReply(this._webview, message.messageId, reply);
		},
		cancelImportUserData: message => {
			let succeeded = false;
			try {
				// cancel() of a finished (or never-started) import is a harmless
				// no-op returning false, like cancelUpdate.
				if (this._currentImportOp?.cancel()) {
					succeeded = true;
				}
			} catch (e) {
				reportException(e);
			}

			webviewIPC.cancelImportUserDataReply(this._webview, message.messageId, {
				succeeded
			});
		}
	};

	private _handleMessage(message: any) {
		dispatchWebviewMessage(() => this._webview, this._handleMessageMap, message);
	}

	private async _fetchRepositoryMods(language: string) {
		const catalog = await this._utils.core.fetchCatalog(language);
		// Record the catalog's latest versions in the user profile, and the
		// offers of the external mods. The tray picks the new versions up
		// through its own watcher on the profile file, so nothing is posted to
		// it here.
		await this._utils.core.syncCatalogToProfile(catalog);
		return catalog;
	}
}

class WindhawkViewProvider implements vscode.WebviewViewProvider {
	public static readonly viewType = 'windhawk.sidebar';

	private _view?: vscode.WebviewView;
	private readonly _extensionUri: vscode.Uri;
	private readonly _extensionPath: string;
	private readonly _utils: AppUtils;
	private _disposables: vscode.Disposable[] = [];
	private _language = 'en';
	private _editedModId?: string;
	private _editedModWasModified = false;
	private _editedModModifiedCounter = 0;
	private _editedModBeingCompiled = false;
	private _editedModCompilationFailed = false;
	private _currentCompileOp: AsyncOperation<InstallModResult> | null = null;

	constructor(
		extensionUri: vscode.Uri,
		extensionPath: string,
		utils: AppUtils
	) {
		this._extensionUri = extensionUri;
		this._extensionPath = extensionPath;
		this._utils = utils;
	}

	public resolveWebviewView(
		webviewView: vscode.WebviewView,
		context: vscode.WebviewViewResolveContext,
		_token: vscode.CancellationToken,
	) {
		this._view = webviewView;

		const localResourceRoots = [vscode.Uri.joinPath(this._extensionUri, 'webview')];
		if (baseDebugReactUiPath) {
			localResourceRoots.push(vscode.Uri.file(baseDebugReactUiPath));
		}

		webviewView.webview.options = {
			// Allow scripts in the webview.
			enableScripts: true,

			// And restrict the webview to only loading content from our extension's `webview` directory.
			localResourceRoots
		};

		webviewView.webview.html = this._getHtmlForWebview(webviewView.webview);

		// Listen for when the view is disposed.
		// This happens when the user closes the view or when the view is closed programmatically.
		webviewView.onDidDispose(() => this.dispose(), null, this._disposables);

		webviewView.webview.onDidReceiveMessage(
			message => this._handleMessage(message),
			null,
			this._disposables
		);

		if (process.env['WINDHAWK_UI_EDITOR_NO_SIDEBAR_CLOSE_WARNING'] !== '1') {
			webviewView.onDidChangeVisibility(() => {
				if (!webviewView.visible && this._editedModId) {
					vscode.window.showInformationMessage(
						'The Windhawk sidebar was closed, perhaps accidentally. ' +
						'Restore sidebar? You can also restore it with Ctrl+B.',
						'Restore sidebar'
					).then(value => {
						if (value === 'Restore sidebar') {
							webviewView.show();
						}
					});
				}
			}, null, this._disposables);
		}

		if (process.env['WINDHAWK_UI_EDITOR_NO_MOD_TAB_CLOSE_WARNING'] !== '1') {
			vscode.window.tabGroups.onDidChangeTabs(({ closed }) => {
				if (!this._editedModId || !closed.some(tab => this._isModSourceTab(tab))) {
					return;
				}

				// Dragging a tab to another group is also reported as closed, so
				// only warn if the mod is gone from all groups.
				const stillOpen = vscode.window.tabGroups.all.some(
					group => group.tabs.some(tab => this._isModSourceTab(tab))
				);
				if (stillOpen) {
					return;
				}

				vscode.window.showInformationMessage(
					'The Windhawk mod tab was closed, perhaps accidentally. ' +
					'Reopen the mod tab?',
					'Reopen mod tab'
				).then(value => {
					if (value === 'Reopen mod tab') {
						this._utils.editorWorkspace.openModSource()
							.then(undefined, e => reportException(e));
					}
				});
			}, null, this._disposables);
		}
	}

	private _isModSourceTab(tab: vscode.Tab) {
		if (!(tab.input instanceof vscode.TabInputText)) {
			return false;
		}

		const modSourceUri = vscode.Uri.file(this._utils.editorWorkspace.getModSourcePath());
		return tab.input.uri.toString(true) === modSourceUri.toString(true);
	}

	public dispose() {
		this._view = undefined;

		while (this._disposables.length) {
			const x = this._disposables.pop();
			if (x) {
				x.dispose();
			}
		}
	}

	private _getHtmlForWebview(webview: vscode.Webview) {
		const csp = [
			`default-src 'none'`,
			`style-src 'unsafe-inline' ${webview.cspSource}`,
			`img-src ${webview.cspSource}`,
			`script-src ${webview.cspSource}`,
			`connect-src ${webview.cspSource}`,
			`font-src ${webview.cspSource}`
		];

		return getHtmlForWebview(webview, this._extensionUri, csp, 'sidebar');
	}

	public fileWasModified(doc: vscode.TextDocument) {
		const modSourcePath = this._utils.editorWorkspace.getModSourcePath();
		if (doc.uri.toString(true) !== vscode.Uri.file(modSourcePath).toString(true)) {
			return;
		}

		this._editedModModifiedCounter++;

		if (!this._editedModWasModified || this._editedModCompilationFailed) {
			this._editedModWasModified = true;
			this._editedModCompilationFailed = false;
			this._utils.editorWorkspace.markEditorModeModAsModified(true);
			webviewIPC.editedModWasModified(this._view?.webview);
		}
	}

	public compileMod() {
		if (!this._view?.visible) {
			this._view?.show(true);
		} else {
			webviewIPC.compileEditedModStart(this._view?.webview);
		}
	}

	private async _postEditedModDetails() {
		if (this._editedModId) {
			const localModId = 'local@' + this._editedModId;
			const modConfig = await this._utils.core.getModConfig(localModId);
			const vscodeConfig = vscode.workspace.getConfiguration();
			webviewIPC.setEditedModDetails(this._view?.webview, {
				modId: this._editedModId,
				modDetails: modConfig,
				modWasModified: this._editedModWasModified,
				noWindhawkExitButton: !!vscodeConfig.get('windhawk.noWindhawkExitButton')
			});
		}
	}

	// The mod's config is written by whatever Windhawk process the user reached
	// for - the app, the tray, another editor window - so what the sidebar shows
	// can be stale by the time this window is looked at again.
	public async reloadEditedModDetails() {
		// A compile rewrites the mod's config; the state it settles on is posted
		// by the compile's own reply.
		if (this._editedModBeingCompiled) {
			return;
		}

		try {
			await this._postEditedModDetails();
		} catch (e) {
			// Nobody asked for this refresh, so it fails quietly: the sidebar
			// keeps the last state it was told, and a notification here would
			// come back on every focus for as long as the failure lasts.
			console.error(e);
		}
	}

	// A mod's config was written, which for the edited mod holds what the
	// sidebar shows.
	public async modConfigChanged(modId: string) {
		if (this._editedModId && modId === 'local@' + this._editedModId) {
			await this.reloadEditedModDetails();
		}
	}

	public async setEditedMod(modId: string, modWasModified: boolean) {
		this._editedModId = modId;
		this._editedModWasModified = modWasModified;
		this._editedModCompilationFailed = false;
		await this._postEditedModDetails();
	}

	private _changeEditedModId(modId: string) {
		this._utils.editorWorkspace.setEditorModeModId(modId);

		this._editedModId = modId;
		webviewIPC.setEditedModId(this._view?.webview, {
			modId
		});
	}

	// Continue under the new id when the core moved the mod there before the
	// compile failed, which leaves it installed there. The new id was free when
	// the compile started, so a mod there is the edited one, unless the old id
	// still holds the configuration.
	private async _followRenameOfFailedCompile(oldModId: string, modId: string) {
		try {
			const moved = await this._utils.core.doesModExist('local@' + modId) &&
				await this._utils.core.getModConfig('local@' + oldModId) === null;
			if (moved) {
				this._changeEditedModId(modId);
			}
		} catch (e) {
			reportException(e);
		}
	}

	public async appSettingsUpdated() {
		const newAppSettings = await this._utils.core.getAppSettings();
		this._language = newAppSettings.language;

		webviewIPC.setNewAppSettings(this._view?.webview, {
			appUISettings: {
				language: this._language
			}
		});
	}

	private readonly _handleMessageMap: Record<string, (message: any) => void | Promise<void>> = {
		getInitialAppSettings: async message => {
			try {
				const appSettings = await this._utils.core.getAppSettings();
				this._language = appSettings.language;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.getInitialAppSettingsReply(this._view?.webview, message.messageId, {
				contractVersion: WEBVIEW_IPC_CONTRACT_VERSION,
				appUISettings: {
					language: this._language
				}
			});
		},
		getInitialSidebarParams: async message => {
			// The catch belongs here, not in _postEditedModDetails: the other
			// caller (setEditedMod) must keep propagating failures so the
			// enter-editor-mode flows abort like they always did.
			try {
				await this._postEditedModDetails();
			} catch (e) {
				reportException(e);
			}
		},
		enableEditedMod: async message => {
			const data: EnableEditedModData = message.data;

			let succeeded = false;
			try {
				if (!this._editedModId) {
					throw new Error('No mod is being edited');
				}

				// The edited mod is always local@, for which setModEnabled is
				// exactly the raw config write (no profile bookkeeping).
				const localModId = 'local@' + this._editedModId;
				await this._utils.core.setModEnabled(localModId, data.enable);

				// The preview shows the mod's config, which this write moved.
				WindhawkPanel.reloadInstalledMods();

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.enableEditedModReply(this._view?.webview, message.messageId, {
				enabled: data.enable,
				succeeded
			});
		},
		enableEditedModLogging: async message => {
			const data: EnableEditedModLoggingData = message.data;

			let succeeded = false;
			try {
				if (!this._editedModId) {
					throw new Error('No mod is being edited');
				}

				const localModId = 'local@' + this._editedModId;
				await this._utils.core.setModLoggingEnabled(localModId, data.enable);

				WindhawkPanel.reloadInstalledMods();

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.enableEditedModLoggingReply(this._view?.webview, message.messageId, {
				enabled: data.enable,
				succeeded
			});
		},
		compileEditedMod: async message => {
			const data: CompileEditedModData = message.data;

			if (this._editedModBeingCompiled) {
				// A compile is already running, so this request builds nothing. Answer it
				// anyway: the webview waits on a reply with no timeout of its own, and a
				// compile request it never hears back about leaves the button spinning
				// and the exit disabled for the rest of the session.
				webviewIPC.compileEditedModReply(this._view?.webview, message.messageId, {
					succeeded: false,
					clearModified: false
				});
				return;
			}

			this._editedModBeingCompiled = true;

			const modifiedCounterStart = this._editedModModifiedCounter;

			let succeeded = false;
			let clearModified = false;
			// The ids of the rename the compile asked the core for, once asked.
			let renaming: { from: string; to: string } | undefined;
			const modSourceFileName = path.basename(this._utils.editorWorkspace.getModSourcePath());

			try {
				windhawkCompilerOutput?.clear();

				if (!this._editedModId) {
					throw new Error('No mod is being edited');
				}

				const oldModId = this._editedModId;
				const localOldModId = 'local@' + this._editedModId;

				const modSource = readModSource(this._utils.editorWorkspace);

				const metadata = await extractMetadataOrThrow(this._utils.core, modSource, this._language);
				if (!metadata.id) {
					throw new Error('Mod id must be specified in the source code');
				}

				const modId = metadata.id;
				const localModId = 'local@' + modId;

				if (modId !== oldModId) {
					if (await this._utils.core.doesModExist(localModId)) {
						throw new Error('Mod id specified in the source code already exists');
					}
				}

				const compileOp = this._utils.core.installMod({
					storageId: localModId,
					source: modSource,
					metadata,
					disabled: data.disabled,
					loggingEnabled: data.loggingEnabled,
					compileLocally: true,
					trackInProfile: false,
					pchFolder: this._utils.editorWorkspace.getWorkspaceFolder(),
					renameFromStorageId: modId !== oldModId ? localOldModId : undefined,
				});
				this._currentCompileOp = compileOp;
				if (modId !== oldModId) {
					renaming = { from: oldModId, to: modId };
				}
				const result = await compileOp.result;

				if (modId !== oldModId) {
					this._changeEditedModId(modId);
				}

				// A successful compile may still have emitted warnings; keep them in
				// the compiler-output channel regardless of what panel is revealed.
				const hasWarnings = appendCompilerWarnings(result.warnings, modSourceFileName);

				// An omitted loggingEnabled preserves the mod's existing state, so
				// query the installed config to learn whether logging ended up on.
				let loggingEnabled = data.loggingEnabled;
				if (loggingEnabled === undefined) {
					const modConfig = await this._utils.core.getModConfig(localModId);
					loggingEnabled = modConfig?.loggingEnabled ?? false;
				}

				if (loggingEnabled) {
					windhawkLogOutput?.createOrShow(true);
				} else if (hasWarnings) {
					// Reveal the warnings without stealing focus from the editor.
					windhawkCompilerOutput?.show(true);
				} else {
					windhawkCompilerOutput?.hide();
				}

				WindhawkPanel.refreshIfExists('Preview', {
					previewModId: localModId
				});

				this._editedModCompilationFailed = false;

				clearModified = (modifiedCounterStart === this._editedModModifiedCounter);
				if (clearModified) {
					this._editedModWasModified = false;
					this._utils.editorWorkspace.markEditorModeModAsModified(false);
				}

				succeeded = true;
			} catch (e) {
				reportCompilerException(e, false, modSourceFileName);
				this._editedModCompilationFailed = true;
				if (renaming) {
					await this._followRenameOfFailedCompile(renaming.from, renaming.to);
				}
			}

			webviewIPC.compileEditedModReply(this._view?.webview, message.messageId, {
				succeeded,
				clearModified
			});

			this._editedModBeingCompiled = false;
		},
		stopCompileEditedMod: async message => {
			try {
				if (this._editedModBeingCompiled) {
					this._currentCompileOp?.cancel();
				}
			} catch (e) {
				reportException(e);
			}
		},
		previewEditedMod: async message => {
			try {
				if (!this._editedModId) {
					throw new Error('No mod is being edited');
				}

				const localModId = 'local@' + this._editedModId;
				await vscode.commands.executeCommand('windhawk.start', {
					title: 'Preview',
					createColumn: vscode.ViewColumn.Beside,
					params: {
						previewModId: localModId
					}
				});
			} catch (e) {
				reportException(e);
			}
		},
		showLogOutput: message => {
			try {
				windhawkLogOutput?.createOrShow();
			} catch (e) {
				reportException(e);
			}
		},
		deleteEditedMod: async message => {
			let succeeded = false;
			try {
				if (!this._editedModId) {
					throw new Error('No mod is being edited');
				}

				await this._utils.core.removeMod('local@' + this._editedModId);

				WindhawkPanel.reloadInstalledMods();

				// The mod leaves the machine while its source stays open, so the
				// session is carrying work with nothing installed behind it. That is
				// the modified state, and marking it is what makes an exit offer to
				// keep the source in drafts instead of dropping it.
				this._editedModModifiedCounter++;
				this._editedModWasModified = true;
				this._editedModCompilationFailed = false;
				this._utils.editorWorkspace.markEditorModeModAsModified(true);

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.deleteEditedModReply(this._view?.webview, message.messageId, {
				succeeded
			});

			try {
				await this._postEditedModDetails();
			} catch (e) {
				reportException(e);
			}
		},
		exitEditorMode: async message => {
			const data: ExitEditorModeData = message.data;

			let succeeded = false;
			try {
				if (!await vscode.workspace.saveAll(true)) {
					throw new Error('Failed to save all files');
				}

				windhawkLogOutput?.dispose();

				if (this._editedModId) {
					if (this._editedModWasModified && data.saveToDrafts) {
						this._utils.editorWorkspace.saveModToDrafts(this._editedModId);
					} else {
						this._utils.editorWorkspace.deleteModFromDrafts(this._editedModId);
					}
				}

				this._editedModId = undefined;
				this._editedModWasModified = false;
				this._editedModCompilationFailed = false;
				await this._utils.editorWorkspace.exitEditorMode();

				succeeded = true;
			} catch (e) {
				reportException(e);
			}

			webviewIPC.exitEditorModeReply(this._view?.webview, message.messageId, {
				succeeded
			});
		}
	};

	private _handleMessage(message: any) {
		dispatchWebviewMessage(() => this._view?.webview, this._handleMessageMap, message);
	}
}

// The default file name a user-data export suggests: a local timestamp plus a
// windhawk-backup base (e.g. 2020-12-25-14h30m05-windhawk-backup.json), so exports
// are self-describing and sort chronologically. The archive's own exportedAt is
// core-stamped in UTC and independent of this name.
function defaultBackupFileName(): string {
	const now = new Date();
	const p = (n: number) => String(n).padStart(2, '0');
	return (
		`${now.getFullYear()}-${p(now.getMonth() + 1)}-${p(now.getDate())}-` +
		`${p(now.getHours())}h${p(now.getMinutes())}m${p(now.getSeconds())}-windhawk-backup.json`
	);
}

// Where a picker opens for a setting's current value: the value itself when it
// is an absolute path, else undefined so the picker opens where VSCode defaults
// to. VSCode drops a defaultUri that does not exist before showing the dialog,
// so a hand-typed or foreign-machine value needs no check here - and a
// synchronous check would block the extension host on a dead network share.
function pickerStartUri(filePath: string | undefined): vscode.Uri | undefined {
	return filePath && path.isAbsolute(filePath) ? vscode.Uri.file(filePath) : undefined;
}

// Read a picked archive file, refusing one past the core's cap by its SIZE first:
// the read pulls the whole document into memory, so a file that cannot be a valid
// archive must be rejected before it is read rather than after. The message is
// worded like the core's own rejection, and the caller's catch surfaces it.
function readArchiveFile(filePath: string): string {
	const { size } = fs.statSync(filePath);
	if (size > MAX_ARCHIVE_BYTES) {
		throw new Error(
			`archive is too large (${size} bytes; the maximum is ${MAX_ARCHIVE_BYTES})`
		);
	}
	return fs.readFileSync(filePath, 'utf8');
}

// The short architecture label Windows users recognize - the vocabulary of the
// Settings "System type" and Task Manager - for each clang target triple.
// Mirrors the core hosts' table (windhawk-core core-host/src/arch.rs). An
// unrecognized triple is surfaced verbatim rather than hidden.
const archLabels: Record<string, string> = {
	'i686-w64-mingw32': 'x86',
	'x86_64-w64-mingw32': 'x64',
	'aarch64-w64-mingw32': 'ARM64',
};

// Rewrite a forwarded compile sub-event's compileTarget from the raw clang triple
// the core emits to the arch label, so the webview's "Compiling <mod> for
// <target>..." line names the target the way every other Windhawk front-end does.
// A marker without one passes through unchanged.
function labelCompileTarget(progress: ImportUserDataProgress): ImportUserDataProgress {
	if (progress.item !== 'mod' || progress.compileTarget === undefined) {
		return progress;
	}
	return {
		...progress,
		compileTarget: archLabels[progress.compileTarget] ?? progress.compileTarget,
	};
}

// Route one message from a webview to its handler. Dispatch is total: a command with
// no handler here, and a handler that fails outside its own error shaping, both still
// answer a request that expects a reply. The webview holds a request pending until its
// reply arrives and has no timeout of its own, so silence on any command is a dead end
// the user cannot leave - which makes answering this side's job, down to a handler that
// declines the work. Mirrors the native host's out-of-scope dispatch (windhawk-core
// ui/src/ipc/dispatch.rs).
function dispatchWebviewMessage(
	getWebview: () => vscode.Webview | undefined,
	handlers: Record<string, (message: any) => void | Promise<void>>,
	message: any
) {
	const { command, ...rest } = message;

	const handler = Object.prototype.hasOwnProperty.call(handlers, command)
		? handlers[command]
		: undefined;
	if (!handler) {
		reportWebviewMessageFailure(getWebview, command, rest,
			new Error(`Unhandled webview command: ${command}`));
		return;
	}

	try {
		Promise.resolve(handler(rest)).catch(
			e => reportWebviewMessageFailure(getWebview, command, rest, e));
	} catch (e) {
		reportWebviewMessageFailure(getWebview, command, rest, e);
	}
}

// Report a message this host could not serve, and answer it if it expects an answer.
// A fire-and-forget message has no reply channel, so for it this is the report alone.
function reportWebviewMessageFailure(
	getWebview: () => vscode.Webview | undefined,
	command: string,
	rest: any,
	e: any
) {
	reportException(e);

	if (rest.type === 'messageWithReply' && typeof rest.messageId === 'number') {
		webviewIPC.commandFailedReply(getWebview(), command, rest.messageId);
	}
}

// The mod source as the user currently sees it: the text of the open mod.wh.cpp
// editor if there is one, otherwise the file on disk.
function readModSource(editorWorkspace: EditorWorkspaceUtils) {
	const modSourcePath = editorWorkspace.getModSourcePath();
	const modSourceUri = vscode.Uri.file(modSourcePath);

	const openEditor = vscode.window.visibleTextEditors.find(
		editor => editor.document.uri.toString(true) === modSourceUri.toString(true)
	);
	if (openEditor) {
		return openEditor.document.getText();
	}

	return fs.readFileSync(modSourcePath, 'utf8');
}

// The user-facing half of a failure here. A reply may carry the same failure to the
// webview as the contract's error object, but that half is for the app to act on:
// this notification is what tells the user, and the webview leaves the telling to it
// in this host (see WireError in the contract).
function reportException(e: any) {
	console.error(e);
	vscode.window.showErrorMessage(e.message);
}

// Surface each failed parseModSource section as its own error notification,
// leaving the other sections' parsing unaffected.
function reportModSourceParseErrors(parsed: ParsedModSource) {
	for (const error of [parsed.errors.metadata, parsed.errors.readme, parsed.errors.initialSettings]) {
		if (error !== undefined) {
			reportException(new Error(error));
		}
	}
}

// Metadata-or-throw convenience over parseModSource for the handlers that
// previously called modSource.extractMetadata directly (which threw on any
// parse failure).
async function extractMetadataOrThrow(core: WindhawkCore, modSource: string, language: string): Promise<ModMetadata> {
	const parsed = await core.parseModSource(modSource, language);
	if (!parsed.metadata) {
		throw new Error(parsed.errors.metadata ?? 'Failed to parse mod metadata');
	}
	return parsed.metadata;
}

// An external mod's terms of the update answer, which a listing entry carries for
// one alone: its revision, and the offer the catalog sync cached for it.
function externalModFields(
	entry: Pick<InstalledModListEntry, 'sourceSha256' | 'externalOffer'>
): Pick<InstalledModProfileFields, 'sourceSha256' | 'externalOffer'> {
	return {
		...(entry.sourceSha256 !== undefined && { sourceSha256: entry.sourceSha256 }),
		...(entry.externalOffer && { externalOffer: entry.externalOffer }),
	};
}

// A storage id with its local@ or external@ prefix stripped, once: the id its
// source declares.
function bareModId(modId: string): string {
	return modId.replace(/^(?:local|external)@/, '');
}

// Whether two ids are one family: `x` and `external@x`, in either order. A
// local@ id is of none.
function isSameFamily(a: string, b: string): boolean {
	const isCatalog = (id: string) => !id.startsWith('local@') && !isExternalModId(id);
	return (
		(isExternalModId(a) && isCatalog(b) && a === EXTERNAL_MOD_PREFIX + b) ||
		(isCatalog(a) && isExternalModId(b) && b === EXTERNAL_MOD_PREFIX + a)
	);
}

// Surface the clang warnings a successful local compile still produced. Append
// them to the compiler-output channel and return whether anything was written,
// so the caller can decide whether to reveal the channel (without stealing
// focus). A clean compile or a precompiled download carries no warnings, so this
// is a no-op there. Given the name of the file the source was read from, the
// output's `<stdin>` locations name that file.
function appendCompilerWarnings(warnings: string | undefined, sourceFileName?: string): boolean {
	if (!warnings) {
		return false;
	}
	if (sourceFileName) {
		warnings = renameStdinLocations(warnings, sourceFileName);
	}
	windhawkCompilerOutput?.append(warnings + '\n');
	return true;
}

// A link to a line and clang column of a source file, its target resolved from
// the line's text when the link is followed.
class SourceColumnLink extends vscode.DocumentLink {
	constructor(
		range: vscode.Range,
		readonly sourceUri: vscode.Uri,
		readonly line: number,
		readonly byteColumn: number
	) {
		super(range);
	}
}

// Links each location in the compiler output that names the edited mod's source
// file to that place in the file.
function provideCompilerOutputLinks(document: vscode.TextDocument, editorWorkspace: EditorWorkspaceUtils) {
	const modSourcePath = editorWorkspace.getModSourcePath();
	const modSourceUri = vscode.Uri.file(modSourcePath);
	const modSourceFileName = path.basename(modSourcePath);

	const links: vscode.DocumentLink[] = [];
	for (let i = 0; i < document.lineCount; i++) {
		for (const location of findSourceLocations(document.lineAt(i).text, modSourceFileName)) {
			const range = new vscode.Range(i, location.start, i, location.end);
			links.push(location.column !== undefined
				? new SourceColumnLink(range, modSourceUri, location.line, location.column)
				: new vscode.DocumentLink(range, modSourceUri.with({ fragment: `${location.line}` })));
		}
	}
	return links;
}

async function resolveCompilerOutputLink(link: vscode.DocumentLink) {
	if (link instanceof SourceColumnLink) {
		const source = await vscode.workspace.openTextDocument(link.sourceUri);
		const column = link.line <= source.lineCount
			? characterColumn(source.lineAt(link.line - 1).text, link.byteColumn)
			: link.byteColumn;
		link.target = link.sourceUri.with({ fragment: `${link.line},${column}` });
	}
	return link;
}

function reportCompilerException(e: any, treatCompilationErrorAsException = false, sourceFileName?: string) {
	if (e instanceof CompilerKilled) {
		windhawkCompilerOutput?.append(e.message + '\n');
		windhawkCompilerOutput?.show();
		return;
	}

	if (!(e instanceof CompilerError)) {
		reportException(e);
		return;
	}

	try {
		let log = '';

		let stdout = e.stdout.trim();
		let stderr = e.stderr.trim();
		if (sourceFileName) {
			stdout = renameStdinLocations(stdout, sourceFileName);
			stderr = renameStdinLocations(stderr, sourceFileName);
		}

		if ((stdout === '' && stderr === '') || e.exitCode !== 1) {
			const exitCodeStr = e.exitCode !== null ? `0x${e.exitCode.toString(16)}` : 'unknown';
			log = `Exit code: ${exitCodeStr}\n`;
		}

		if (stdout !== '') {
			if (log !== '') {
				log += '\n';
			}
			log += stdout + '\n';
		}

		if (stderr !== '') {
			if (log !== '') {
				log += '\n';
			}
			log += stderr + '\n';
		}

		windhawkCompilerOutput?.append(log);
		windhawkCompilerOutput?.show();

		if (treatCompilationErrorAsException) {
			reportException(e);
		}
	} catch (e) {
		reportException(e);
	}
}

// https://stackoverflow.com/a/6234804
function escapeHtml(unsafe: string) {
	return unsafe
		.replace(/&/g, "&amp;")
		.replace(/</g, "&lt;")
		.replace(/>/g, "&gt;")
		.replace(/"/g, "&quot;")
		.replace(/'/g, "&#039;");
}

function getHtmlForWebview(
	webview: vscode.Webview,
	extensionUri: vscode.Uri,
	cspRules: string[],
	bodyDataContent: string,
	bodyDataParams?: any
): string {
	const nonce = crypto.randomBytes(16).toString('hex');

	const cspRulesWithNonce = cspRules.map(rule =>
		rule.startsWith('script-src ') ? rule + ` 'nonce-${nonce}'` : rule
	);

	const webviewPathOnDisk = baseDebugReactUiPath
		? vscode.Uri.file(baseDebugReactUiPath)
		: vscode.Uri.joinPath(extensionUri, 'webview');

	const baseWebviewUri = webview.asWebviewUri(webviewPathOnDisk);
	let html = fs.readFileSync(vscode.Uri.joinPath(webviewPathOnDisk, 'index.html').fsPath, 'utf8');

	// The base href, the CSP and the body markers are injected by patching the
	// bundled template. A template change which drops either anchor tag has to
	// fail here, not silently produce a webview without a CSP.
	const headTag = '<head>';
	if (!html.includes(headTag)) {
		throw new Error('The webview template has no <head> tag to inject the Content-Security-Policy into');
	}

	// The replacements go through replacer functions, not replacement strings,
	// so that a `$` sequence in an injected value is inserted verbatim instead
	// of being expanded as a replacement pattern.
	html = html.replace(headTag, () => `<head>
		<base href="${baseWebviewUri.toString()}/">
		<meta http-equiv="Content-Security-Policy" content="${cspRulesWithNonce.join('; ')};">
		<script nonce="${nonce}">(() => {
			let lastFocused = null;
			document.addEventListener('focusin', (e) => { lastFocused = e.target; });
			document.addEventListener('focusout', () => {
				setTimeout(() => {
					if (document.hasFocus() && (!document.activeElement || document.activeElement === document.body)) {
						lastFocused = null;
					}
				}, 0);
			});
			window.addEventListener('focus', () => {
				setTimeout(() => {
					if (lastFocused && (!document.activeElement || document.activeElement === document.body)) {
						lastFocused.focus();
					}
				}, 0);
			});
		})();</script>
	`);

	const dataParams = bodyDataParams ? ` data-params="${escapeHtml(JSON.stringify(bodyDataParams))}"` : '';
	const dataVscodeContext = ` data-vscode-context='{"preventDefaultContextMenuItems": true}'`;

	const bodyTagRegex = /<body([^>]*)>/;
	if (!bodyTagRegex.test(html)) {
		throw new Error('The webview template has no <body> tag to inject the webview parameters into');
	}

	html = html.replace(bodyTagRegex, (_match, bodyAttributes: string) =>
		`<body data-content="${bodyDataContent}"${dataParams}${dataVscodeContext}${bodyAttributes}>`);

	return html;
}
