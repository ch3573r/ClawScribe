import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import ts from "typescript";

const require = createRequire(import.meta.url);
const testsDir = path.dirname(fileURLToPath(import.meta.url));
const projectRoot = path.resolve(testsDir, "..", "..");

function resolveLocalModule(specifier, parentDir) {
  if (specifier.startsWith("@/")) {
    return path.join(projectRoot, "src", specifier.slice(2));
  }

  if (specifier.startsWith(".")) {
    return path.resolve(parentDir, specifier);
  }

  return null;
}

function resolveWithExtension(modulePath) {
  const candidates = [
    modulePath,
    `${modulePath}.ts`,
    `${modulePath}.tsx`,
    `${modulePath}.js`,
    `${modulePath}.mjs`,
    path.join(modulePath, "index.ts"),
    path.join(modulePath, "index.tsx"),
    path.join(modulePath, "index.js"),
  ];

  const resolved = candidates.find((candidate) => fs.existsSync(candidate));
  if (!resolved) {
    throw new Error(`Unable to resolve test module: ${modulePath}`);
  }
  // Tests name the entry file relative to the frontend folder while imports
  // resolve to absolute paths; one spelling keeps a file to one instance.
  return path.resolve(resolved);
}

// Transpiling is the expensive part and its result depends only on the file,
// so each file is transpiled once per test process. The size and modification
// time are part of the key because a few tests write the file they then load.
const compiledScripts = new Map();

function compileModule(resolvedPath) {
  const stat = fs.statSync(resolvedPath);
  const key = `${resolvedPath}\0${stat.size}\0${stat.mtimeMs}`;
  let script = compiledScripts.get(key);
  if (!script) {
    const source = fs.readFileSync(resolvedPath, "utf8");
    const compiled = ts.transpileModule(source, {
      compilerOptions: {
        esModuleInterop: true,
        jsx: ts.JsxEmit.ReactJSX,
        module: ts.ModuleKind.CommonJS,
        target: ts.ScriptTarget.ES2020,
      },
    }).outputText;
    script = new vm.Script(compiled, { filename: resolvedPath });
    compiledScripts.set(key, script);
  }
  return script;
}

// Every call evaluates the module graph anew, so each test gets its own module
// state and its own mocks. Within one call a file is evaluated once, as in the
// application: `loaded` holds the modules of the graph being built.
export function loadTsModule(filePath, mocks = {}, loaded = new Map()) {
  const resolvedPath = resolveWithExtension(filePath);
  const known = loaded.get(resolvedPath);
  if (known) {
    return known.exports;
  }
  const script = compileModule(resolvedPath);

  const module = { exports: {} };
  loaded.set(resolvedPath, module);
  const parentDir = path.dirname(resolvedPath);
  const localRequire = (specifier) => {
    if (Object.prototype.hasOwnProperty.call(mocks, specifier)) {
      return mocks[specifier];
    }

    const localModule = resolveLocalModule(specifier, parentDir);
    if (localModule) {
      return loadTsModule(localModule, mocks, loaded);
    }

    return require(specifier);
  };

  script.runInNewContext({
    console,
    exports: module.exports,
    globalThis,
    module,
    require: localRequire,
    window: globalThis.window,
    document: globalThis.document,
    navigator: globalThis.navigator,
    localStorage: globalThis.localStorage,
    sessionStorage: globalThis.sessionStorage,
    URL: globalThis.URL,
    URLSearchParams: globalThis.URLSearchParams,
    Date: globalThis.Date,
    Error: globalThis.Error,
    Event: globalThis.Event,
    CustomEvent: globalThis.CustomEvent,
    AbortController: globalThis.AbortController,
    HTMLElement: globalThis.HTMLElement,
    NodeFilter: globalThis.NodeFilter,
    setTimeout: globalThis.setTimeout,
    clearTimeout: globalThis.clearTimeout,
    setInterval: globalThis.setInterval,
    clearInterval: globalThis.clearInterval,
  });

  return module.exports;
}
