import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';

const { defaultTitleDate, displayMeetingTitle } = loadTsModule('src/lib/meeting-title.ts');
const { firstDayOfWeek, monthGrid, parseIsoDate, shiftIsoDate, toIsoDate } = loadTsModule('src/lib/date-input.ts');
const { sidebarRowKey } = loadTsModule('src/lib/sidebarMeetings.ts');
// Objects from the loaded module come from another realm; compare their JSON.
const same = (actual, expected) => assert.equal(JSON.stringify(actual), JSON.stringify(expected));

test('default recording titles read as a local date and time without changing other titles', () => {
  const date = defaultTitleDate('Meeting 16_12_26_09_30_05');
  assert.equal(date.getFullYear(), 2026);
  assert.equal(date.getMonth(), 11);
  assert.equal(date.getDate(), 16);
  assert.equal(date.getHours(), 9);
  assert.equal(displayMeetingTitle('Meeting 16_12_26_09_30_05', 'de-DE'), 'Meeting 16.12.2026, 09:30');
  assert.equal(displayMeetingTitle('Meeting 16_12_26_09_30_05', 'en-GB'), 'Meeting 16 Dec 2026, 09:30');
  for (const title of ['Weekly standup', 'Meeting 31_02_26_09_30_05', 'Meeting 16_12_26_09_30', 'Meeting 16_12_26_24_00_00 extra']) {
    assert.equal(displayMeetingTitle(title, 'de-DE'), title);
  }
});

test('the date control keeps ISO calendar days and builds six-week grids from the first weekday', () => {
  assert.equal(toIsoDate(parseIsoDate('2026-12-20')), '2026-12-20');
  assert.equal(parseIsoDate('2026-02-30'), null);
  assert.equal(parseIsoDate('20.12.2026'), null);
  assert.equal(shiftIsoDate('2026-01-31', 0, 1), '2026-02-28', 'months clamp to the last day');
  assert.equal(shiftIsoDate('2026-12-31', 1), '2027-01-01');
  assert.equal(shiftIsoDate('2026-12-20', -7), '2026-12-13');
  const monday = monthGrid(2026, 11, 1);
  assert.equal(monday.length, 42);
  assert.equal(monday[0].iso, '2026-11-30', 'December 2026 starts on a Tuesday, so a Monday grid opens on 30 November');
  assert.equal(monday.find(day => day.inMonth).iso, '2026-12-01');
  assert.equal(monthGrid(2026, 11, 0)[0].iso, '2026-11-29');
  assert.ok([0, 1, 6].includes(firstDayOfWeek('de-DE')));
});

test('a sidebar meeting row is one tab stop whose actions are reached with arrow keys', () => {
  same(sidebarRowKey('ArrowRight', 0, 3), { focus: 1 });
  same(sidebarRowKey('ArrowRight', 2, 3), { focus: 2 });
  same(sidebarRowKey('ArrowLeft', 0, 3), { focus: 0 });
  same(sidebarRowKey('Escape', 2, 3), { focus: 0 });
  assert.equal(sidebarRowKey('Escape', 0, 3), null, 'Escape on the row itself is left to other handlers');
  same(sidebarRowKey('F2', 0, 3), { action: 'rename' });
  same(sidebarRowKey('Delete', 1, 3), { action: 'trash' });
  assert.equal(sidebarRowKey('Enter', 0, 3), null);
  assert.equal(sidebarRowKey('ArrowRight', -1, 3), null);
});
