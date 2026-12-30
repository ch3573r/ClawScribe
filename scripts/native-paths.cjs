const { spawnSync } = require('node:child_process');

// Keep these in sync with the PR filters. Release pushes always run the suite.
const paths = [
  'frontend/src-tauri/**',
  'llama-helper/**',
  'Cargo.toml',
  'Cargo.lock',
  'rust-toolchain.toml',
  '.cargo/**',
  'frontend/scripts/portable-ggml.cmake',
  'frontend/scripts/build-encoder.sh',
  'scripts/verify-release-assets.mjs',
  '.github/actions/build-encoder/**',
  'frontend/scripts/*.ps1',
  '!frontend/scripts/prepare-release-resources.ps1',
  '!frontend/scripts/test-packaged-acceptance.ps1',
  'frontend/scripts/*.mjs',
  '.github/actions/vulkan-sdk/**',
  '.github/workflows/native-library-tests.yml',
  'scripts/native-paths.cjs',
  'scripts/find-tested-tree.cjs',
];

function hasNativeChanges(before, head) {
  if (![before, head].every(sha => /^[0-9a-f]{40}$/.test(sha))) return true;
  const specs = paths.map(p => p.startsWith('!') ? ':(exclude,glob)' + p.slice(1) : ':(glob)' + p);
  // Only an explicit clean diff can skip tests. Missing commits and Git errors
  // fall back to testing the entire head.
  return spawnSync('git', ['diff', '--quiet', '--no-renames', before, head, '--', ...specs]).status !== 0;
}

module.exports = hasNativeChanges;
module.exports.paths = paths;
