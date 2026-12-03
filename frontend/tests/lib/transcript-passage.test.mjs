import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';

const { selectedTranscriptPassage } = loadTsModule('src/lib/transcript-passage');

function transcript() {
  let documentText = '';
  const node = text => {
    const start = documentText.length;
    documentText += text;
    return { start, end: documentText.length, text };
  };
  const outside = node('Summary');
  const label = node('[00:01] Dana');
  const first = node('Please send the revised plan');
  node('Mark as task');
  node('[00:02] [Silence]');
  node('[00:03] Alex');
  const last = node('to the team tomorrow.');
  const rows = [['a', first], ['silent', null], ['c', last]].map(([id, text]) => ({
    dataset: { segmentId: id }, querySelector: () => text,
  }));

  function range(startContainer, startOffset, endContainer, endOffset) {
    return {
      START_TO_START: 0, END_TO_END: 2,
      startContainer, startOffset, endContainer, endOffset,
      get start() { return this.startContainer.start + this.startOffset; },
      get end() { return this.endContainer.start + this.endOffset; },
      selectNodeContents(node) { this.setStart(node, 0); this.setEnd(node, node.text.length); },
      setStart(node, offset) { this.startContainer = node; this.startOffset = offset; },
      setEnd(node, offset) { this.endContainer = node; this.endOffset = offset; },
      intersectsNode(node) { return node.start <= this.end && node.end >= this.start; },
      compareBoundaryPoints(how, other) { return how === 0 ? this.start - other.start : this.end - other.end; },
      toString() { return documentText.slice(this.start, this.end); },
    };
  }

  return {
    root: {
      contains: node => node !== outside,
      querySelectorAll: () => rows,
      ownerDocument: { createRange: () => range() },
    },
    select: (...args) => {
      const selected = range(...args);
      return { rangeCount: 1, isCollapsed: selected.start === selected.end, getRangeAt: () => selected };
    },
    outside, label, first, last,
  };
}

function assertPassage(actual, ids, text) {
  assert.ok(actual);
  assert.deepEqual([...actual.transcriptIds], ids);
  assert.equal(actual.selectedText, text);
}

test('collects a multi-row selection without speaker labels, timestamps or controls', () => {
  const { root, select, first, last } = transcript();
  assertPassage(selectedTranscriptPassage(root, select(first, 7, last, 11)), ['a', 'silent', 'c'], 'send the revised plan to the team');
});

test('clips a single transcript row and ignores a row touched only at its boundary', () => {
  const { root, select, first, last } = transcript();
  assertPassage(selectedTranscriptPassage(root, select(first, 7, first, 11)), ['a'], 'send');
  assertPassage(selectedTranscriptPassage(root, select(first, first.text.length, last, 11)), ['c'], 'to the team');
});

test('ignores collapsed selections, labels alone and ranges extending outside the transcript', () => {
  const { root, select, outside, label, first } = transcript();
  assert.equal(selectedTranscriptPassage(root, select(first, 7, first, 7)), undefined);
  assert.equal(selectedTranscriptPassage(root, select(label, 0, label, label.text.length)), undefined);
  assert.equal(selectedTranscriptPassage(root, select(outside, 0, first, 11)), undefined);
});
