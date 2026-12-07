import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  profileFolder,
  resolveDataFolder,
} from "../desktop/profile-folder.mjs";

async function snapshotFiles(dir) {
  const out = new Map();
  async function walk(current) {
    const entries = await fs.readdir(current, { withFileTypes: true });
    for (const entry of entries) {
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) await walk(full);
      else out.set(path.relative(dir, full), await fs.readFile(full));
    }
  }
  await walk(dir);
  return out;
}

async function writeTree(root, entries) {
  for (const [rel, content] of Object.entries(entries)) {
    const full = path.join(root, rel);
    await fs.mkdir(path.dirname(full), { recursive: true });
    await fs.writeFile(full, content);
  }
}

test("a fresh start creates and uses Marklore-Electron", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  try {
    const folder = profileFolder(root);
    assert.equal(folder, path.join(root, "Marklore-Electron"));
    const stat = await fs.stat(folder);
    assert.equal(stat.isDirectory(), true);
    await assert.rejects(fs.access(path.join(root, "Marklore")));
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});

test("an Electron Marklore profile moves to Marklore-Electron with every file byte-identical", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  const oldDir = path.join(root, "Marklore");
  const files = {
    "Local Storage/leveldb/000003.log": Buffer.from([
      0x00, 0x01, 0xfe, 0xff, 0x7f, 0x80, 0x41, 0x00, 0x0a,
    ]),
    "Local Storage/leveldb/CURRENT": Buffer.from("MANIFEST-000001\n"),
    "Local Storage/leveldb/MANIFEST-000001": Buffer.from([
      0x1a, 0x02, 0x00, 0x09, 0x88, 0x99, 0xaa, 0xbb,
    ]),
    Preferences: Buffer.from('{"spellcheck":{"dictionary":"en-US"}}'),
    "session.json": Buffer.from('{"tabs":[{"title":"中文笔记"}],"drafts":{}}'),
    "recent.json": Buffer.from('["C:\\\\notes\\\\a.md"]'),
    "desktop-settings.json": Buffer.from('{"closeToTray":true}'),
    "text-rendering.json": Buffer.from('{"mode":"auto","scale":1.5}'),
    "backups/note.md": Buffer.from("# Backup\r\nContent\r\n"),
    "fonts/verified.json": Buffer.from('{"test.woff2":{"size":12}}'),
    "ai/access.json": Buffer.from('{"libraries":[{"path":"D:\\\\Notes"}]}'),
    "ai/proposals/p1.json": Buffer.from('{"id":"p1","status":"pending"}'),
    "ai/marks/m1.json": Buffer.from('{"file":"a.md","marks":[]}'),
    "ai/runs/r1.json": Buffer.from('{"id":"r1","status":"done"}'),
  };
  try {
    await writeTree(oldDir, files);
    const before = await snapshotFiles(oldDir);
    const folder = profileFolder(root);
    const newDir = path.join(root, "Marklore-Electron");
    assert.equal(folder, newDir);
    await assert.rejects(fs.access(oldDir));
    const after = await snapshotFiles(newDir);
    assert.deepEqual([...after.keys()].sort(), [...before.keys()].sort());
    for (const [rel, bytes] of before) {
      assert.equal(Buffer.compare(after.get(rel), bytes), 0, `${rel} matches`);
    }
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});

test("a legacy folio-notes Electron profile moves to Marklore-Electron", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  const oldDir = path.join(root, "folio-notes");
  try {
    await writeTree(oldDir, {
      "Local Storage/leveldb/CURRENT": "MANIFEST-000001\n",
      "session.json": "folio-notes",
    });
    const folder = profileFolder(root);
    assert.equal(folder, path.join(root, "Marklore-Electron"));
    assert.equal(
      await fs.readFile(path.join(folder, "session.json"), "utf8"),
      "folio-notes",
    );
    await assert.rejects(fs.access(oldDir));
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});

test("an existing Marklore-Electron profile wins and the old one is left alone", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  try {
    await writeTree(path.join(root, "Marklore"), {
      "Local Storage/leveldb/CURRENT": "old\n",
      "session.json": "old",
    });
    await writeTree(path.join(root, "Marklore-Electron"), {
      "Local Storage/leveldb/CURRENT": "new\n",
      "session.json": "new",
    });
    assert.equal(profileFolder(root), path.join(root, "Marklore-Electron"));
    assert.equal(
      await fs.readFile(path.join(root, "Marklore", "session.json"), "utf8"),
      "old",
    );
    assert.equal(
      await fs.readFile(
        path.join(root, "Marklore-Electron", "session.json"),
        "utf8",
      ),
      "new",
    );
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});

test("a Marklore folder without Electron markers is left untouched and Marklore-Electron is created", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  try {
    const nativeDir = path.join(root, "Marklore");
    await writeTree(nativeDir, {
      "session.json": '{"native":true}',
      "recent.json": "[]",
      "desktop-settings.json": "{}",
      "ai/access.json": '{"libraries":[]}',
      "backups/b.md": "keep",
      "state.json": '{"version":1}',
    });
    const before = await snapshotFiles(nativeDir);
    const folder = profileFolder(root);
    assert.equal(folder, path.join(root, "Marklore-Electron"));
    assert.equal((await fs.stat(folder)).isDirectory(), true);
    const after = await snapshotFiles(nativeDir);
    assert.deepEqual([...after.keys()].sort(), [...before.keys()].sort());
    for (const [rel, bytes] of before) {
      assert.equal(Buffer.compare(after.get(rel), bytes), 0);
    }

    // Empty Marklore directory without Electron markers is also left untouched.
    const emptyRoot = await fs.mkdtemp(
      path.join(os.tmpdir(), "marklore-appdata-empty-"),
    );
    try {
      await fs.mkdir(path.join(emptyRoot, "Marklore"));
      const resolved = resolveDataFolder({
        env: { APPDATA: emptyRoot },
        appDataDir: emptyRoot,
        executable: path.join(emptyRoot, "Marklore.exe"),
        packaged: true,
        migrate: false,
      });
      assert.equal(
        resolved.userData,
        path.join(emptyRoot, "Marklore-Electron"),
      );
      assert.equal(
        profileFolder(emptyRoot),
        path.join(emptyRoot, "Marklore-Electron"),
      );
      assert.equal(
        (await fs.stat(path.join(emptyRoot, "Marklore"))).isDirectory(),
        true,
      );
    } finally {
      await fs.rm(emptyRoot, { recursive: true, force: true });
    }
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});

test("a failed move keeps the old folder, logs it, and retries on the next start", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  const oldDir = path.join(root, "Marklore");
  const newDir = path.join(root, "Marklore-Electron");
  try {
    await writeTree(oldDir, {
      "Local Storage/leveldb/LOCK": "lock",
      "session.json": '{"tabs":[1]}',
      "ai/access.json": '{"libraries":[]}',
    });
    const logs = [];
    const log = (message, error) => logs.push({ message, error });
    if (process.platform === "win32") {
      // Hold an open handle inside the folder so Windows refuses to rename it.
      const handle = await fs.open(
        path.join(oldDir, "Local Storage", "leveldb", "LOCK"),
        "r+",
      );
      try {
        assert.equal(profileFolder(root, { log }), oldDir);
        assert.equal(logs.length, 1);
        await assert.rejects(fs.access(newDir));
        assert.equal(
          resolveDataFolder({
            env: { APPDATA: root },
            appDataDir: root,
            executable: path.join(root, "Marklore.exe"),
            packaged: true,
            migrate: false,
          }).userData,
          oldDir,
        );
      } finally {
        await handle.close();
      }
      // Next start succeeds once the handle is released.
      assert.equal(profileFolder(root, { log }), newDir);
      await assert.rejects(fs.access(oldDir));
      assert.equal(
        await fs.readFile(path.join(newDir, "session.json"), "utf8"),
        '{"tabs":[1]}',
      );
      assert.equal(
        await fs.readFile(path.join(newDir, "ai", "access.json"), "utf8"),
        '{"libraries":[]}',
      );
    }

    // Injected error fallback (and concurrent completion).
    const locked = profileFolder(root, {
      exists: (p) =>
        p.endsWith("Marklore") ||
        p.endsWith(path.join("Marklore", "Local Storage")),
      rename: () => {
        throw Object.assign(Error("busy"), { code: "EPERM" });
      },
      log,
    });
    assert.equal(locked, path.join(root, "Marklore"));
    const raced = profileFolder(root, {
      exists: (p) =>
        p.endsWith("Marklore") ||
        p.endsWith(path.join("Marklore", "Local Storage")) ||
        false,
      rename: () => {
        throw Object.assign(Error("exists"), { code: "EEXIST" });
      },
      log,
    });
    assert.equal(raced, path.join(root, "Marklore"));
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});

test("portable mode keeps its own data folder unchanged", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "marklore-appdata-"));
  const appDir = path.join(root, "app");
  const appData = path.join(root, "roaming");
  const executable = path.join(appDir, "Marklore.exe");
  try {
    await fs.mkdir(path.join(appDir, "data"), { recursive: true });
    await fs.mkdir(appData, { recursive: true });

    const mcpResolved = resolveDataFolder({
      env: { APPDATA: appData },
      appDataDir: appData,
      executable,
      packaged: true,
      migrate: false,
    });
    assert.equal(mcpResolved.portable, true);
    assert.equal(mcpResolved.userData, path.join(appDir, "data"));
    await assert.rejects(fs.access(path.join(appData, "Marklore-Electron")));

    const mainResolved = resolveDataFolder({
      env: { APPDATA: appData },
      appDataDir: appData,
      executable,
      packaged: true,
      migrate: true,
    });
    assert.equal(mainResolved.portable, true);
    assert.equal(mainResolved.userData, path.join(appDir, "data"));
    assert.equal(
      mainResolved.profileData,
      path.join(appData, "Marklore-Electron"),
    );
    assert.equal(
      (await fs.stat(path.join(appData, "Marklore-Electron"))).isDirectory(),
      true,
    );
  } finally {
    await fs.rm(root, { recursive: true, force: true });
  }
});
