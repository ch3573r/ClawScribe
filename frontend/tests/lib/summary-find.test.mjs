import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';

globalThis.NodeFilter ??= { SHOW_TEXT: 4 };
const { findSummaryText, collectSummaryRanges } = loadTsModule('src/lib/summary-find.ts');

function createMockTree(spec, parent = null) {
  if (typeof spec === 'string') {
    return { nodeType: 3, data: spec, parentElement: parent };
  }
  const el = {
    nodeType: 1,
    tagName: spec.tag.toUpperCase(),
    parentElement: parent,
    children: [],
    closest(selector) {
      const tags = selector.split(',').map(part => part.trim().toUpperCase());
      let cur = this;
      while (cur) {
        if (tags.includes(cur.tagName)) return cur;
        cur = cur.parentElement;
      }
      return null;
    },
  };
  el.children = (spec.children ?? []).map(child => createMockTree(child, el));
  return el;
}

function createMockDocument(root) {
  const texts = [];
  const walk = node => {
    if (node.nodeType === 3) texts.push(node);
    else for (const child of node.children) walk(child);
  };
  walk(root);
  return {
    createTreeWalker() {
      let index = 0;
      return { nextNode: () => texts[index++] ?? null };
    },
    createRange() {
      return {
        startContainer: null,
        startOffset: 0,
        endContainer: null,
        endOffset: 0,
        setStart(node, offset) { this.startContainer = node; this.startOffset = offset; },
        setEnd(node, offset) { this.endContainer = node; this.endOffset = offset; },
      };
    },
  };
}

test('find-in-summary locates task text and citation links inside table cells without crossing cell boundaries', () => {
  const root = createMockTree({
    tag: 'div',
    children: [
      {
        tag: 'table',
        children: [
          {
            tag: 'tr',
            children: [
              { tag: 'th', children: [{ tag: 'p', children: ['Task'] }] },
              { tag: 'th', children: [{ tag: 'p', children: ['Owner'] }] },
              { tag: 'th', children: [{ tag: 'p', children: ['Due'] }] },
            ],
          },
          {
            tag: 'tr',
            children: [
              {
                tag: 'td',
                children: [
                  {
                    tag: 'p',
                    children: [
                      'Send the budget ',
                      { tag: 'a', children: ['00:02:37'] },
                    ],
                  },
                ],
              },
              { tag: 'td', children: [{ tag: 'p', children: ['Dana'] }] },
              { tag: 'td', children: [{ tag: 'p', children: [''] }] },
            ],
          },
        ],
      },
    ],
  });
  root.ownerDocument = createMockDocument(root);

  const taskMatches = collectSummaryRanges(root, 'budget');
  assert.equal(taskMatches.length, 1);
  assert.equal(taskMatches[0].startContainer.data, 'Send the budget ');

  const citationMatches = collectSummaryRanges(root, '00:02:37');
  assert.equal(citationMatches.length, 1);
  assert.equal(citationMatches[0].startContainer.data, '00:02:37');

  const spanningMatches = collectSummaryRanges(root, 'budget 00:02:37');
  assert.equal(spanningMatches.length, 1);
  assert.equal(spanningMatches[0].startContainer.data, 'Send the budget ');
  assert.equal(spanningMatches[0].endContainer.data, '00:02:37');

  const acrossCells = collectSummaryRanges(root, '00:02:37Dana');
  assert.equal(acrossCells.length, 0);

  const inlineSpanMatches = findSummaryText(['Send the budget ', '00:02:37'], '00:02:37');
  assert.equal(inlineSpanMatches.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(inlineSpanMatches[0])), {
    start: { span: 1, offset: 0 },
    end: { span: 1, offset: 8 },
  });
});
