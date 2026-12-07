// Electron Marklore keeps its user profile in %APPDATA%\Marklore-Electron
// (moving an existing Electron %APPDATA%\Marklore or %APPDATA%\folio-notes
// folder there once via an atomic same-volume rename). Folders without
// Chromium/Electron markers are left untouched so non-Electron profiles at
// %APPDATA%\Marklore are never taken over. If the rename fails (e.g. a running
// instance or MCP process holds a file lock), this run keeps using the old
// folder and the next start tries again. Both the main process and the MCP
// server resolve the data folder through this module.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { isPortable, portableDir } from "./portable.mjs";

export const profileName = "Marklore-Electron";
export const legacyProfileNames = ["Marklore", "folio-notes"];

// Files/directories created by Chromium in every Electron userData directory.
// Checking these ensures a non-Electron folder at %APPDATA%\Marklore is never
// renamed or adopted.
export const ELECTRON_MARKERS = [
  "Local Storage",
  "Session Storage",
  "Preferences",
  "Local State",
  "Network",
  "Code Cache",
  "GPUCache",
  "IndexedDB",
  "Partitions",
];

export function hasElectronMarkers(dir, exists = fs.existsSync) {
  return ELECTRON_MARKERS.some((name) => exists(path.join(dir, name)));
}

// The folder Electron's app.getPath("appData") gives on each system.
export function defaultAppData(
  env = process.env,
  platform = process.platform,
  home = os.homedir(),
) {
  if (platform === "win32")
    return env.APPDATA || path.join(home, "AppData", "Roaming");
  if (platform === "darwin")
    return path.join(home, "Library", "Application Support");
  return env.XDG_CONFIG_HOME || path.join(home, ".config");
}

export function profileFolder(
  appData,
  {
    migrate = true,
    exists = fs.existsSync,
    rename = fs.renameSync,
    mkdir = fs.mkdirSync,
    log = (message, error) => console.warn(message, error?.message || error),
  } = {},
) {
  const current = path.join(appData, profileName);
  if (exists(current)) return current;
  for (const name of legacyProfileNames) {
    const legacy = path.join(appData, name);
    if (!exists(legacy) || !hasElectronMarkers(legacy, exists)) continue;
    if (!migrate) return legacy;
    try {
      rename(legacy, current);
      return current;
    } catch (error) {
      if (exists(current)) return current;
      log(
        `Marklore: could not move profile from ${legacy} to ${current}; keeping old folder for this run:`,
        error,
      );
      return legacy;
    }
  }
  if (migrate) {
    try {
      mkdir(current, { recursive: true });
    } catch (error) {
      log(`Marklore: could not create profile folder ${current}:`, error);
    }
  }
  return current;
}

export function resolveDataFolder({
  env = process.env,
  appDataDir = null,
  executable = process.execPath,
  packaged = !/^electron(\.exe)?$/i.test(path.basename(executable)),
  migrate = false,
  exists = fs.existsSync,
  rename = fs.renameSync,
  mkdir = fs.mkdirSync,
  log,
} = {}) {
  const isolated = env.FOLIO_DATA_DIR;
  if (isolated && path.isAbsolute(isolated)) {
    return { userData: isolated, profileData: isolated, portable: false };
  }
  const portable = Boolean(
    !isolated && packaged && isPortable(executable, exists),
  );
  const stand = env.FOLIO_PROFILE_DIR;
  const resolveProfile = () =>
    stand && path.isAbsolute(stand)
      ? stand
      : profileFolder(appDataDir || defaultAppData(env), {
          migrate,
          exists,
          rename,
          mkdir,
          ...(log ? { log } : {}),
        });
  if (portable) {
    return {
      userData: portableDir(executable),
      profileData: migrate ? resolveProfile() : null,
      portable: true,
    };
  }
  const profileData = resolveProfile();
  return { userData: profileData, profileData, portable: false };
}
