import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function source(path: string): string {
  return readFileSync(resolve(import.meta.dir, "..", path), "utf8");
}

describe("F7.5 tracked folder frontend contract", () => {
  const app = source("App.tsx");
  const section = source("components/TrackedFoldersSection.tsx");
  const ipc = source("ipc/trackedFolders.ts");

  test("uses dedicated composition and read-only content commands", () => {
    for (const command of [
      "tracked_folders_list",
      "tracked_folders_add",
      "tracked_folders_remove",
      "tracked_folder_list_directory",
      "tracked_folder_read_file",
      "tracked_folder_search",
    ]) {
      expect(ipc).toContain(`"${command}"`);
    }
    expect(ipc).toContain("sessionId");
    expect(ipc).toContain("folderId");
    expect(ipc).toContain("relativePath");
    expect(ipc).not.toContain('"read_file"');
    expect(ipc).not.toContain('"search_files"');
  });

  test("blank Main project selection adopts a durable owner before mode-based Project Root opening", () => {
    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf('// "Restore workspace to before this turn"', controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    const ownerStart = controls.indexOf("const ensureProjectOwner = async (): Promise<string> =>");
    const ownerEnd = controls.indexOf("const handleRootClick", ownerStart);
    const owner = controls.slice(ownerStart, ownerEnd);
    const openStart = controls.indexOf("const handleOpenProjectFolder = async () =>");
    const openEnd = controls.indexOf("const handleRecentProject", openStart);
    const open = controls.slice(openStart, openEnd);
    const pickerAt = open.indexOf("const picked = await pickWorkspaceRoot()");
    const ensureAt = owner.indexOf("ownerSessionId = await ensureSession()");
    const adoptAt = owner.indexOf(
      "await adoptBlankCodeModeStore(surfaceCodeMode, ownerSessionId)",
    );
    const refreshAt = owner.indexOf("await refreshStatus(ownerSessionId)");
    expect(pickerAt).toBeGreaterThan(-1);
    expect(open).toContain("const ownerSessionId = await ensureProjectOwner()");
    expect(ensureAt).toBeGreaterThan(-1);
    expect(adoptAt).toBeGreaterThan(ensureAt);
    expect(refreshAt).toBeGreaterThan(adoptAt);
    expect(controls).toContain('openPanelDocked("projectRoot", ownerSessionId)');
    expect(open).toContain("await openProjectRootForSelectedMode(ownerSessionId)");
  });

  test("Project Root mounts the feature only for a durable Main owner", () => {
    const drawerStart = app.indexOf("function CodeFilesDrawer");
    const drawerEnd = app.indexOf("function WorkspaceTreeRows", drawerStart);
    const drawer = app.slice(drawerStart, drawerEnd);
    expect(drawer).toContain(
      'workspaceRoot && surfaceSessionId && workspaceStatus?.ownerKind === "main_session"',
    );
    expect(drawer).toContain("<TrackedFoldersSection");
    expect(drawer).toContain("useTrackedFolders(trackedFoldersVisible ? surfaceSessionId : null)");
    expect(drawer).toContain('data-tracked-folder-add="true"');
    expect(drawer).toContain('data-writable-folder-add="true"');
    expect(drawer).toContain('pickProjectRootFolder("Add read/write folder to this workspace")');
    expect(drawer).toContain("addAdditionalWritableLocation(targetSessionId, path)");
    expect(drawer).not.toContain("Working in: {effectiveKind}");
    expect(section).not.toContain("ensureSession");
    expect(section).not.toContain("adoptBlankCodeModeStore");
  });

  test("Project Root shows Read/Write tooltips on normal hover without leaking the parent path", () => {
    const drawerStart = app.indexOf("function CodeFilesDrawer");
    const drawerEnd = app.indexOf("function WorkspaceTreeRows", drawerStart);
    const drawer = app.slice(drawerStart, drawerEnd);
    const readStart = drawer.indexOf('data-tracked-folder-add="true"');
    const readEnd = drawer.indexOf("</button>", readStart);
    const writeStart = drawer.indexOf('data-writable-folder-add="true"');
    const writeEnd = drawer.indexOf("</button>", writeStart);
    const readButton = drawer.slice(readStart, readEnd);
    const writeButton = drawer.slice(writeStart, writeEnd);
    const projectRootHeader = drawer.slice(drawer.indexOf('data-project-root-path={browseRoot}'), readStart);

    expect(readButton).toContain("Read");
    expect(writeButton).toContain("Write");
    expect(readButton).toContain("data-help={TRACKED_FOLDER_ADD_TITLE}");
    expect(writeButton).toContain('data-help="Add read/write folder to this workspace"');
    expect(drawer).toContain('const helpMode = useSessionUiStore((state) => state.helpMode)');
    expect(readButton).toContain("title={helpMode ? undefined : TRACKED_FOLDER_ADD_TITLE}");
    expect(writeButton).toContain('title={helpMode ? undefined : "Add read/write folder to this workspace"}');
    // A title on the entire header propagates the current project-path tooltip
    // to the Read/Write hitboxes, hiding their intended help on normal hover.
    expect(projectRootHeader).toContain('data-project-root-path={browseRoot}');
    expect(projectRootHeader).not.toContain("title=");
    expect(projectRootHeader).not.toContain("codeModeWorkspaceTitle");
  });

  test("Project Root shows session-owned writable paths and refreshes after permission changes", () => {
    const drawer = app.slice(app.indexOf("function CodeFilesDrawer"), app.indexOf("function WorkspaceTreeRows"));
    const locationsIpc = source("ipc/workspaceLocations.ts");
    expect(drawer).toContain("listAdditionalWritableLocations(surfaceSessionId)");
    expect(drawer).toContain("writableLocationsState?.sessionId === surfaceSessionId");
    expect(drawer).toContain('data-writable-folders-section="true"');
    expect(drawer).toContain("<WritableFolderExplorer key={location.path}");
    expect(drawer).toContain("path={location.path} busy={addingWritableFolder}");
    const explorer = source("components/WritableFolderExplorer.tsx");
    expect(explorer).toContain("data-writable-folder-path={path}");
    expect(explorer).toContain("writableFolderDirectory(sessionId, root, path)");
    expect(explorer).toContain("writableFolderGitDiff(sessionId, path, view)");
    expect(explorer).toContain('aria-expanded={expanded}');
    expect(drawer).toContain("removeAdditionalWritableLocation(targetSessionId, path)");
    expect(drawer).toContain("request === revision");
    expect(drawer).toContain("window.removeEventListener(WRITABLE_LOCATIONS_CHANGED, changed)");
    expect(locationsIpc.match(/notifyLocationsChanged\(sessionId\)/g)?.length).toBe(2);
    expect(locationsIpc).toContain("sessionId,");
    expect(locationsIpc).not.toContain("workspaceRoot");
  });

  test("composer folder choices use the existing workspace capability registration and reveal Project Folder", () => {
    const composer = app.slice(app.indexOf("const MemoizedChatComposerControlRow"), app.indexOf("function BubbleIcon"));
    const handlerStart = composer.indexOf("const addWorkspaceFolderFromComposer = async");
    const handlerEnd = composer.indexOf("const handleFileInputChange", handlerStart);
    expect(handlerStart).toBeGreaterThanOrEqual(0);
    expect(handlerEnd).toBeGreaterThan(handlerStart);
    const handler = composer.slice(handlerStart, handlerEnd);
    expect(composer).toContain('"Add read only folder/context"');
    expect(composer).toContain('"Add read/write folder/context"');
    expect(composer).toContain('data-composer-folder-read');
    expect(composer).toContain('data-composer-folder-write');
    expect(composer).not.toContain("data-composer-folder-attach");
    expect(handler).toContain('workspaceSelection !== "project"');
    expect(handler).toContain('status.ownerKind !== "main_session"');
    expect(handler).toContain('status.projectRoot && !sameWorkspacePath(status.projectRoot, initial.workspaceRoot)');
    expect(handler).not.toContain('|| !status.projectRoot');
    expect(handler).toContain("await trackedFoldersAdd(ownerSessionId, path)");
    expect(handler).toContain("await addAdditionalWritableLocation(ownerSessionId, path)");
    expect(handler).toContain('await openPanelDocked("projectRoot", ownerSessionId)');
    expect(handler).not.toContain("addSmartPasteAttachment");
    expect(handler).not.toContain("folderSourceText");
    expect(app).toContain('id: "attach-folder-read"');
    expect(app).toContain('id: "attach-folder-write"');
  });

  test("read-only folder list refreshes on external session-scoped composition mutations", () => {
    expect(ipc).toContain('TRACKED_FOLDERS_CHANGED = "codedweller:tracked-folders-changed"');
    expect(ipc.match(/notifyTrackedFoldersChanged\(sessionId\)/g)?.length).toBe(2);
    expect(section).toContain("window.addEventListener(TRACKED_FOLDERS_CHANGED, changed)");
    expect(section).toContain("window.removeEventListener(TRACKED_FOLDERS_CHANGED, changed)");
    expect(section).toContain("(event as CustomEvent<string>).detail === sessionId");
  });

  test("blank Project Root selection adopts the new durable Main owner", () => {
    const drawerStart = app.indexOf("function CodeFilesDrawer");
    const drawerEnd = app.indexOf("function WorkspaceTreeRows", drawerStart);
    const drawer = app.slice(drawerStart, drawerEnd);
    const pickerAt = drawer.indexOf("const picked = await pickWorkspaceRoot()");
    const ensureAt = drawer.indexOf("ownerSessionId = await ensureSession()");
    const adoptAt = drawer.indexOf(
      "await adoptBlankCodeModeStore(surfaceCodeMode, ownerSessionId)",
    );
    expect(pickerAt).toBeGreaterThan(-1);
    expect(ensureAt).toBeGreaterThan(pickerAt);
    expect(adoptAt).toBeGreaterThan(ensureAt);
    expect(drawer).toContain(
      "onClick={() => void selectProjectRoot().catch(() => undefined)}",
    );
  });

  test("read ranges are all-or-nothing to match the Rust command contract", () => {
    expect(ipc).toContain("startLine: number;");
    expect(ipc).toContain("endLine: number;");
    expect(ipc).not.toContain("startLine?: number;");
    expect(ipc).not.toContain("endLine?: number;");
  });

  test("content evidence carries the admitted tracked-root physical identity", () => {
    expect(ipc.match(/canonicalPath: string;/g)?.length ?? 0).toBeGreaterThanOrEqual(4);
    expect(ipc.match(/directoryIdentity: string;/g)?.length ?? 0).toBeGreaterThanOrEqual(4);
  });

  test("renders explicit read-only composition without Code Mode mutation controls", () => {
    expect(section).toContain('TRACKED_FOLDER_ADD_TITLE = "Add read-only folder to this workspace"');
    expect(section).toContain("Tracked folders");
    expect(section).toContain("Read-only");
    expect(section).toContain("Missing");
    expect(section).toContain("Identity changed");
    expect(section).toContain("Unreadable");
    expect(section).toContain("Remove");
    expect(section).not.toContain("No tracked folders.");
    expect(section).not.toContain("+ folder");
    expect(section).not.toContain("setDiffScope");
    expect(section).not.toContain("selectFile");
    expect(section).not.toContain("registerPendingDiff");
    expect(section).not.toContain("checkoutBranch");
  });

  test("renders structured Tauri failures as readable messages", () => {
    expect(section).toContain('import { describeError } from "../lib/describeError"');
    expect(section.match(/describeError\(/g)?.length ?? 0).toBeGreaterThanOrEqual(3);
    expect(section).not.toContain("String(listError)");
    expect(section).not.toContain("String(addError)");
    expect(section).not.toContain("String(removeError)");
  });
});
