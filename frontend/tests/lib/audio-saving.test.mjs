import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const STILL_SAVING = 'The audio is still being saved. Try again when saving has finished.';
const PENDING_MESSAGE = 'Recording saved to the library. The audio is still being saved.';
const { recordingStopNotice } = loadTsModule('src/lib/recording-stop-notice.ts');
const { meetingRecoveryWarning, recordingOutcome } = loadTsModule('src/lib/recording-outcome.ts');
const { withAudioSaving, isStillSavingAudio, audioActionError } = loadTsModule('src/lib/audio-saving.ts');
const { archiveReview } = loadTsModule('src/lib/archive-review.ts');

test('a pending audio save is not a failed save in the stop notice', () => {
  const notice = recordingStopNotice({
    recording_mode: 'live', audio_saved: null, audio_pending: true, audio_save_failed: false, transcript_count: 4,
  }, 0);
  assert.deepEqual({ ...notice }, { tone: 'success', title: 'Recording saved', description: PENDING_MESSAGE });

  const audioOnly = recordingStopNotice({ recording_mode: 'audio_only', audio_saved: null, audio_pending: true }, 0);
  assert.equal(audioOnly.description, PENDING_MESSAGE);

  // Without a pending save the previous texts stay.
  assert.equal(recordingStopNotice({ recording_mode: 'live', audio_saved: true, transcript_count: 7 }, 2).description, '7 transcript segments saved.');
  assert.match(recordingStopNotice({ recording_mode: 'audio_only', audio_saved: true }, 0).description, /choose Transcribe/);
});

test('the stop notice mentions lost audio only when the meeting needs attention', () => {
  const stop = facts => recordingStopNotice({ recording_mode: 'live', audio_saved: true, capture_incomplete: true, ...facts }, 0);
  const short = stop({ capture_lost_ms: 200, other_capture_gaps: false });
  assert.equal(short.tone, 'success', 'a loss below the threshold gives no warning');
  assert.doesNotMatch(short.description, /lost|gap/i);

  for (const facts of [{ capture_lost_ms: 1_500 }, { capture_lost_ms: null }, {}, { capture_lost_ms: 10, other_capture_gaps: true }]) {
    const notice = stop(facts);
    assert.equal(notice.tone, 'warning', JSON.stringify(facts));
    assert.match(notice.description, /Some audio was lost during capture/);
  }

  // A short loss while the audio is still being saved stays a plain success.
  assert.equal(stop({ capture_lost_ms: 200, audio_saved: null, audio_pending: true }).description, PENDING_MESSAGE);
});

test('warnings after Stop say the audio is still being saved instead of offering it', () => {
  const notice = recordingStopNotice({
    recording_mode: 'live', audio_saved: null, audio_pending: true, transcription_incomplete: true,
  }, 0);
  assert.equal(notice.tone, 'warning');
  assert.match(notice.description, /The live transcript is incomplete\./);
  assert.match(notice.description, /Use Retranscribe when the audio has been saved\./);
  assert.match(notice.description, /The audio is still being saved\.$/);
  assert.doesNotMatch(notice.description, /Audio could not|Audio was not kept|If audio is available/);
});

test('the meeting banner hides the audio reason while saving and shows it after a failure', () => {
  const outcome = recordingOutcome({ audio_save_failed: true });
  assert.equal(meetingRecoveryWarning(outcome, { audioSaving: true }), null);
  assert.match(meetingRecoveryWarning(outcome), /Audio could not be fully saved.*Automatic notes are paused\./);
  // Other reasons stay while saving.
  const incomplete = meetingRecoveryWarning(recordingOutcome({ audio_save_failed: true, transcription_incomplete: true }), { audioSaving: true });
  assert.match(incomplete, /The live transcript is incomplete\. Use Retranscribe when the audio has been saved\./);
  assert.doesNotMatch(incomplete, /Audio could not/);
});

test('a meeting whose audio is being saved is not in needs attention', () => {
  const row = {
    id: 'meeting-a', has_folder: true, has_transcript: true, has_summary: true, summary_status: 'completed',
    pending_file_sync: false, recording_source: 'recording', duration_seconds: 60,
    audio_save_failed: true, transcription_incomplete: false,
  };
  const failed = archiveReview(row);
  assert.equal(failed.needsAttention, true);
  assert.ok(failed.warnings.includes('Audio needs recovery'));

  const saving = withAudioSaving(row, new Set(['meeting-a']));
  assert.equal(saving.audio_saving, true);
  const review = archiveReview(saving);
  assert.equal(review.needsAttention, false);
  assert.deepEqual([...review.warnings], []);
  // Other meetings are untouched.
  assert.equal(withAudioSaving(row, new Set(['meeting-b'])), row);
});

test('the core\'s "still being saved" answer is recognised and kept as it is', () => {
  assert.equal(isStillSavingAudio(STILL_SAVING), true);
  assert.equal(isStillSavingAudio(new Error(STILL_SAVING)), true);
  assert.equal(isStillSavingAudio('Something else'), false);
  assert.equal(audioActionError(STILL_SAVING, 'Could not delete the meeting. Try again.'), STILL_SAVING);
  assert.equal(audioActionError('disk full', 'Could not delete the meeting. Try again.'), 'Could not delete the meeting. Try again.');
});

function setupStore(answers) {
  const hooks = createHookHarness();
  const listeners = new Map();
  const calls = [];
  let unsubscribe = null;
  const react = {
    ...hooks.react,
    // Subscribe once, as React does, so the store starts its listeners.
    useSyncExternalStore(subscribe, getSnapshot) {
      unsubscribe ??= subscribe(() => {});
      return getSnapshot();
    },
  };
  const store = loadTsModule('src/hooks/useAudioSaving.ts', {
    react,
    '@tauri-apps/api/core': { invoke: command => {
      calls.push(command);
      assert.equal(command, 'get_meetings_saving_audio');
      return answers.shift() ?? Promise.resolve([]);
    } },
    '@tauri-apps/api/event': { listen: async (name, callback) => {
      listeners.set(name, callback);
      return () => listeners.delete(name);
    } },
  });
  const render = id => hooks.render(() => store.useAudioSaving(id));
  return { store, render, listeners, calls, stop: () => { unsubscribe?.(); hooks.unmount(); } };
}

test('the saving state replaces the failed state and clears on the finished event', async t => {
  const first = deferred();
  const view = setupStore([first.promise, Promise.resolve([])]);
  t.after(view.stop);
  assert.equal(view.render('meeting-a'), false);
  // Opening a view asks the core.
  assert.deepEqual(view.calls, ['get_meetings_saving_audio']);
  first.resolve(['meeting-a']);
  await flush();
  assert.equal(view.render('meeting-a'), true);
  assert.equal(view.render('meeting-b'), false);

  view.listeners.get('recording-audio-finished')({ payload: { meeting_id: 'meeting-a', audio_saved: true } });
  assert.equal(view.render('meeting-a'), false, 'the event clears the state at once');
  await flush();
  assert.equal(view.render('meeting-a'), false);
});

test('while a save runs the store keeps asking, also when the answer has not changed', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const saving = () => Promise.resolve(['meeting-a']);
  const view = setupStore([saving(), saving(), saving(), Promise.resolve([])]);
  t.after(view.stop);
  view.render('meeting-a');
  await flush();
  assert.equal(view.render('meeting-a'), true);
  assert.equal(view.calls.length, 1);
  t.mock.timers.tick(10_000);
  await flush();
  assert.equal(view.calls.length, 2);
  // The second answer equals the first; a missed finished event must still be noticed later.
  t.mock.timers.tick(10_000);
  await flush();
  assert.equal(view.calls.length, 3);
  t.mock.timers.tick(10_000);
  await flush();
  assert.equal(view.calls.length, 4);
  assert.equal(view.render('meeting-a'), false);
});

test('a stop with pending audio marks the meeting, and an older answer cannot bring it back after it finished', async t => {
  const stale = deferred();
  const view = setupStore([Promise.resolve([]), stale.promise, Promise.resolve([])]);
  t.after(view.stop);
  view.render('meeting-a');
  await flush();
  view.listeners.get('recording-stopped')({ payload: { meeting_id: 'meeting-a', audio_pending: true } });
  assert.equal(view.render('meeting-a'), true);
  // A stop without pending audio marks nothing.
  view.listeners.get('recording-stopped')({ payload: { meeting_id: 'meeting-b', audio_pending: false } });
  assert.equal(view.render('meeting-b'), false);

  const asked = view.store.refreshAudioSaving();
  view.listeners.get('recording-audio-finished')({ payload: { meeting_id: 'meeting-a', audio_saved: false } });
  stale.resolve(['meeting-a']);
  await asked;
  await flush();
  assert.equal(view.render('meeting-a'), false);
});

test('the recording ID falls back to the core state only for the current session', async () => {
  const { activeRecordingId } = loadTsModule('src/hooks/useActiveRecordingId.ts', {
    '@/services/recordingService': { recordingService: {} },
  });
  const binding = { sessionId: 'session-1', recordingId: 'recording-1' };
  assert.equal(activeRecordingId({ isRecording: true, sessionId: 'session-1', binding, snapshot: null }), 'recording-1');
  assert.equal(activeRecordingId({ isRecording: true, sessionId: 'session-2', binding, snapshot: null }), null);
  assert.equal(activeRecordingId({ isRecording: true, sessionId: 'session-2', binding, snapshot: { sessionId: 'session-2', recordingId: 'recording-2' } }), 'recording-2');
  assert.equal(activeRecordingId({ isRecording: true, sessionId: 'session-2', binding: null, snapshot: { sessionId: 'session-1', recordingId: 'recording-1' } }), null);
  assert.equal(activeRecordingId({ isRecording: false, sessionId: 'session-1', binding, snapshot: null }), null);

  const hooks = createHookHarness();
  const states = [];
  const { useActiveRecordingId } = loadTsModule('src/hooks/useActiveRecordingId.ts', {
    react: hooks.react,
    '@/services/recordingService': { recordingService: { getRecordingState: async () => {
      states.push('get_recording_state');
      return { is_recording: true, session_id: 'session-2', recording_id: 'recording-2' };
    } } },
  });
  let session = 'session-2';
  const render = () => hooks.render(() => useActiveRecordingId(true, session, binding));
  assert.equal(render(), null);
  await flush();
  assert.equal(render(), 'recording-2', 'a reload during the recording still finds the ID');
  assert.deepEqual(states, ['get_recording_state']);
  // A newer session does not reuse the older answer.
  session = 'session-3';
  assert.equal(render(), null);
  await flush();
  assert.equal(render(), null);
  // The start event's binding needs no question.
  session = 'session-1';
  const asked = states.length;
  assert.equal(render(), 'recording-1');
  await flush();
  assert.equal(states.length, asked);
  hooks.unmount();
});
