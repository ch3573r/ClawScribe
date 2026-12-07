import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { loadTsModule } from "./load-ts-module.mjs";

function fixture(t, files) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "clawscribe-loader-"));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  for (const [name, source] of Object.entries(files)) {
    fs.writeFileSync(path.join(directory, name), source);
  }
  return directory;
}

test("a file shared by two modules is evaluated once per load and anew per load", (t) => {
  const directory = fixture(t, {
    "counter.ts": "export const state = { count: 0 };\nexport function bump(): number { return ++state.count; }\n",
    "left.ts": "import { bump } from './counter';\nexport const left = bump();\n",
    "right.ts": "import { bump } from './counter';\nexport const right = bump();\n",
    "entry.ts": "import { left } from './left';\nimport { right } from './right';\nimport { state } from './counter';\nexport const seen = [left, right, state.count];\n",
  });
  const entry = path.join(directory, "entry.ts");

  // The array comes from another realm, so compare a copy made in this one.
  assert.deepEqual([...loadTsModule(entry).seen], [1, 2, 2]);
  // A second load starts from fresh module state.
  assert.deepEqual([...loadTsModule(entry).seen], [1, 2, 2]);
});

test("mocks apply to the whole graph and differ between loads", (t) => {
  const directory = fixture(t, {
    "inner.ts": "import { value } from 'injected';\nexport const inner = value;\n",
    "entry.ts": "import { inner } from './inner';\nexport const result = inner;\n",
  });
  const entry = path.join(directory, "entry.ts");

  assert.equal(loadTsModule(entry, { injected: { value: "first" } }).result, "first");
  assert.equal(loadTsModule(entry, { injected: { value: "second" } }).result, "second");
});

test("a file rewritten between loads is transpiled again", (t) => {
  const directory = fixture(t, { "entry.ts": "export const value: string = 'before';\n" });
  const entry = path.join(directory, "entry.ts");

  assert.equal(loadTsModule(entry).value, "before");
  fs.writeFileSync(entry, "export const value: string = 'afterwards';\n");
  assert.equal(loadTsModule(entry).value, "afterwards");
});

test("an entry named by another spelling of its path is the instance its imports see", (t) => {
  const directory = fixture(t, {
    "entry.ts": "import { seenByHelper } from './helper';\nexport const marker = {};\nexport const check = () => seenByHelper() === marker;\n",
    "helper.ts": "import * as entry from './entry';\nexport const seenByHelper = () => entry.marker;\n",
  });
  // Tests name entries relative to the frontend folder; imports resolve to
  // normalized absolute paths. Without a common spelling the helper would
  // load a second copy of the entry.
  const spelledDifferently = `${directory}${path.sep}.${path.sep}entry.ts`;
  assert.equal(loadTsModule(spelledDifferently).check(), true);
});
