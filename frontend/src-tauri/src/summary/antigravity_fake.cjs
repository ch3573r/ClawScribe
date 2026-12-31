// Synthetic fixture using the observed Antigravity stream envelope.
const fs = require('node:fs');
const path = require('node:path');
const mode = process.argv[2];
const args = process.argv.slice(3);

const send = event => console.log(JSON.stringify(event));
const result = fields => send({ event: 'result', result: { status: 'SUCCESS', response: 'Meeting notes', ...fields } });
let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', data => input += data);
process.stdin.on('end', () => {
  const home = process.env.HOME;
  const cwd = process.cwd();
  const isolated = home && path.dirname(home) === path.dirname(cwd);
  const initialHomeFiles = isolated ? fs.readdirSync(home) : null;
  // Only write if the parent isolated HOME beside the fixture workspace.
  if (isolated) {
    fs.mkdirSync(path.join(home, '.gemini'));
    fs.writeFileSync(path.join(home, '.gemini', 'synthetic-history.json'), '{}');
  }
  fs.appendFileSync(path.join(__dirname, 'observed.ndjson'), JSON.stringify({
    args, input, cwd, initialFiles: fs.readdirSync(cwd), home, initialHomeFiles,
    userProfile: process.env.USERPROFILE, autoUpdateDisabled: process.env.AGY_CLI_DISABLE_AUTO_UPDATE,
    env: Object.keys(process.env), pid: process.pid,
  }) + '\n');
  if (args[0] === '--version') {
    console.log(mode === 'bad-version' ? 'Unrecognized version text' : '1.5.16');
    return;
  }
  if (args[0] === '--print=/usage') {
    const failures = {
      'usage-signed-out': 'Not signed in. Fixture account: private@example.invalid',
      'usage-offline': 'Failed to authenticate: dial tcp: lookup example.invalid: no such host',
      'usage-quota': 'AGY_ERROR: {"code":"RESOURCE_EXHAUSTED","message":"Private diagnostic"}',
      'usage-ambiguous': 'Fixture account unavailable: private@example.invalid',
    };
    if (failures[mode]) {
      console.error(failures[mode]);
      process.exitCode = 1;
    } else if (mode === 'usage-signed-out-json') {
      send({ status: 'ERROR', error: { code: 'UNAUTHENTICATED', message: 'Private diagnostic' } });
      process.exitCode = 1;
    } else if (mode === 'usage-malformed') console.log('Unrecognized usage output');
    else send({ status: 'SUCCESS', command: { name: mode === 'usage-other' ? 'other' : 'usage' } });
    return;
  }
  if (mode === 'hang') { setInterval(() => {}, 1000); return; }
  if (mode === 'stdout-limit') { process.stdout.write('x'.repeat(8 * 1024 * 1024 + 1)); return; }
  if (mode === 'stderr-limit') { process.stderr.write('x'.repeat(256 * 1024 + 1)); return; }
  if (args[0] !== '--print=' || !input.endsWith('\n') || input.trimEnd().includes('\n')) {
    result({ status: 'ERROR', response: '', error: 'Missing stream input' });
    process.exitCode = 1;
    return;
  }
  send({ event: 'init', conversation_id: 'fixture', init: { cwd, tools: [], permission_mode: 'request-review' } });
  send({ event: 'step_update', step_update: { response: 'Intermediate output' } });
  switch (mode) {
    case 'signed-out':
      console.error('Authentication required. Fixture account: private@example.invalid');
      process.exitCode = 3;
      break;
    case 'usage-error':
      console.error('Unknown option: --sandbox');
      process.exitCode = 2;
      break;
    case 'timeout-result':
      result({ finished_reason: 'print_timeout' });
      process.exitCode = 3;
      break;
    case 'timeout-stderr':
      console.error('AGY_ERROR: {"code":"PRINT_TIMEOUT","message":"Private diagnostic"}');
      process.exitCode = 3;
      break;
    case 'interrupted':
      result({ finished_reason: 'interrupted' });
      break;
    case 'nonzero-success':
      result({});
      process.exitCode = 3;
      break;
    default:
      result({ finished_reason: '' });
  }
});
