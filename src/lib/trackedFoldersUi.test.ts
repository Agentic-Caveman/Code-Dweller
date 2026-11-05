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

  test("blank Main project selection adopts a durable owner and does not open Project Root", () => {
    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf('// "Restore workspace to before this turn"', controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    const ownerStart = controls.indexOf("const ensureProjectOwner = async () =>");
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
    expect(open).toContain("await ensureProjectOwner()");
    expect(ensureAt).toBeGreaterThan(-1);
    expect(adoptAt).toBeGreaterThan(ensureAt);
    expect(refreshAt).toBeGreaterThan(adoptAt);
    // Scenario B of the three-mode workspace plan: selecting a project never
    // opens the Project Root panel on its own.
    expect(controls).not.toContain('openPanelDocked("projectRoot"');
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
    expect(drawer).toContain("addAdditionalWritableLocation(targetRoot, path)");
    expect(drawer).not.toContain("Working in: {effectiveKind}");
    expect(section).not.toContain("ensureSession");
    expect(section).not.toContain("adoptBlankCodeModeStore");
  });

  test("Project Root uses compact Read/Write add controls without native duplicate tooltips", () => {
    const drawerStart = app.indexOf("function CodeFilesDrawer");
    const drawerEnd = app.indexOf("function WorkspaceTreeRows", drawerStart);
    const drawer = app.slice(drawerStart, drawerEnd);
    const readStart = drawer.indexOf('data-tracked-folder-add="true"');
    const readEnd = drawer.indexOf("</button>", readStart);
    const writeStart = drawer.indexOf('data-writable-folder-add="true"');
    const writeEnd = drawer.indexOf("</button>", writeStart);
    const readButton = drawer.slice(readStart, readEnd);
    const writeButton = drawer.slice(writeStart, writeEnd);

    expect(readButton).toContain("Read");
    expect(writeButton).toContain("Write");
    expect(readButton).toContain("data-help={TRACKED_FOLDER_ADD_TITLE}");
    expect(writeButton).toContain('data-help="Add read/write folder to this workspace"');
    expect(readButton).not.toContain("title=");
    expect(writeButton).not.toContain("title=");
  });

  test("Project Root shows persisted writable paths and refreshes after permission changes", () => {
    const drawer = app.slice(app.indexOf("function CodeFilesDrawer"), app.indexOf("function WorkspaceTreeRows"));
    const locationsIpc = source("ipc/workspaceLocations.ts");
    expect(drawer).toContain("listAdditionalWritableLocations(workspaceRoot)");
    expect(drawer).toContain("writableLocationsState?.root === workspaceRoot");
    expect(drawer).toContain('data-writable-folders-section="true"');
    expect(drawer).toContain("data-writable-folder-path={location.path}");
    expect(drawer).toContain("{displayPath(location.path)}");
    expect(drawer).toContain("Read/write");
    expect(drawer).toContain("removeAdditionalWritableLocation(targetRoot, path)");
    expect(drawer).toContain("request === revision");
    expect(drawer).toContain("window.removeEventListener(WRITABLE_LOCATIONS_CHANGED, changed)");
    expect(locationsIpc.match(/notifyLocationsChanged\(workspaceRoot\)/g)?.length).toBe(2);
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
