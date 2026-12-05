import assert from "node:assert/strict";
import path from "node:path";
import { afterEach, describe, mock, test } from "node:test";
import { fileURLToPath } from "node:url";
import { BlockNoteSchema, cleanHTMLToMarkdown, markdownToHTML } from "@blocknote/core";
import { loadTsModule } from "./load-ts-module.mjs";

const modulePath = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
  "src",
  "lib",
  "blocknote-markdown.ts",
);

describe("blocksToMarkdownSafely", () => {
  afterEach(() => {
    mock.restoreAll();
  });

  test("returns markdown when conversion succeeds", async () => {
    const { blocksToMarkdownSafely } = loadTsModule(modulePath);
    const blocksToMarkdownLossy = mock.fn(async () => "# Summary");
    const editor = { blocksToMarkdownLossy };

    const result = await blocksToMarkdownSafely(editor, [], {
      source: "test-success",
    });

    assert.equal(result.markdown, "# Summary");
    assert.equal(result.ok, true);
    assert.equal(blocksToMarkdownLossy.mock.callCount(), 1);
  });

  test("returns fallback markdown when conversion throws", async () => {
    const { blocksToMarkdownSafely } = loadTsModule(modulePath);
    const error = new Error("conversion failed");
    const blocksToMarkdownLossy = mock.fn(async () => {
      throw error;
    });
    const consoleError = mock.method(console, "error", () => {});

    const result = await blocksToMarkdownSafely(
      { blocksToMarkdownLossy },
      [{ id: "block-1" }],
      {
        source: "test-fallback",
        fallbackMarkdown: "existing markdown",
      },
    );

    assert.equal(result.markdown, "existing markdown");
    assert.equal(result.ok, false);
    assert.equal(consoleError.mock.callCount(), 1);
    assert.equal(
      consoleError.mock.calls[0].arguments[0],
      "Failed to convert BlockNote blocks to markdown",
    );
    assert.equal(consoleError.mock.calls[0].arguments[1].source, "test-fallback");
    assert.equal(consoleError.mock.calls[0].arguments[1].blocksCount, 1);
    assert.equal(consoleError.mock.calls[0].arguments[1].error, undefined, 'conversion errors may contain note text');
  });

  test("omits markdown when conversion throws without fallback", async () => {
    const { blocksToMarkdownSafely } = loadTsModule(modulePath);
    const blocksToMarkdownLossy = mock.fn(async () => {
      throw new Error("conversion failed");
    });
    mock.method(console, "error", () => {});

    const result = await blocksToMarkdownSafely(
      { blocksToMarkdownLossy },
      [],
      {
        source: "test-empty-fallback",
      },
    );

    assert.equal(result.markdown, undefined);
    assert.equal(result.ok, false);
  });

  test("escapes literal pipes in non-code table cells without mutating input blocks", async () => {
    const { blocksToMarkdownSafely } = loadTsModule(modulePath);
    const blocks = [
      {
        id: "p1",
        type: "paragraph",
        content: [{ type: "text", text: "Keep A | B outside tables", styles: {} }],
        children: [],
      },
      {
        id: "t1",
        type: "table",
        content: {
          type: "tableContent",
          headerRows: 1,
          rows: [
            {
              cells: [
                { type: "tableCell", content: [{ type: "text", text: "Task", styles: {} }] },
                { type: "tableCell", content: [{ type: "text", text: "Owner", styles: {} }] },
                { type: "tableCell", content: [{ type: "text", text: "Due", styles: {} }] },
              ],
            },
            {
              cells: [
                {
                  type: "tableCell",
                  content: [
                    { type: "text", text: "Compare A | B and ", styles: {} },
                    { type: "text", text: "x | y", styles: { code: true } },
                    { type: "text", text: " ", styles: {} },
                    {
                      type: "link",
                      href: "#clawscribe-source-abc123",
                      content: [{ type: "text", text: "00:02:37", styles: {} }],
                    },
                  ],
                },
                { type: "tableCell", content: [] },
                { type: "tableCell", content: [] },
              ],
            },
          ],
        },
        children: [],
      },
    ];
    const snapshot = structuredClone(blocks);
    let captured;
    const result = await blocksToMarkdownSafely(
      {
        blocksToMarkdownLossy: async (input) => {
          captured = input;
          return "| Task | Owner | Due |\n| --- | --- | --- |\n| ok | | |";
        },
      },
      blocks,
      { source: "test-table-pipes" },
    );

    assert.equal(result.ok, true);
    assert.deepEqual(blocks, snapshot, "caller blocks must not be mutated");
    assert.equal(captured[0].content[0].text, "Keep A | B outside tables");
    const rowCells = captured[1].content.rows[1].cells[0].content;
    assert.equal(rowCells[0].text, "Compare A \\| B and ");
    assert.equal(rowCells[1].text, "x | y", "inline code stays unescaped for remark-gfm");
    assert.equal(rowCells[3].href, "#clawscribe-source-abc123");
  });

  test("escapes pipes in link labels of a table cell and keeps an existing backslash literal", () => {
    const { escapeTableCellPipes } = loadTsModule(modulePath);
    const cell = (content) => ({ type: "tableCell", content });
    const blocks = [{
      id: "t1",
      type: "table",
      content: {
        type: "tableContent",
        rows: [{
          cells: [
            cell([{ type: "link", href: "https://example.com/a|b", content: [{ type: "text", text: "A | B", styles: {} }] }]),
            cell([{ type: "link", href: "https://example.com", content: "C | D" }]),
            cell([{ type: "text", text: "e \\| f", styles: {} }]),
          ],
        }],
      },
      children: [],
    }];
    const cells = escapeTableCellPipes(blocks)[0].content.rows[0].cells;
    assert.equal(cells[0].content[0].content[0].text, "A \\| B");
    assert.equal(cells[0].content[0].href, "https://example.com/a|b");
    assert.equal(cells[1].content[0].content, "C \\| D");
    assert.equal(cells[2].content[0].text, "e \\\\\\| f");
    assert.equal(blocks[0].content.rows[0].cells[1].content[0].content, "C | D", "input stays untouched");
    const plain = [{ id: "p1", type: "paragraph", content: [{ type: "text", text: "no table", styles: {} }], children: [] }];
    assert.equal(escapeTableCellPipes(plain), plain, "summaries without a table pass through as the same array");
  });

  test("BlockNote schema and markdown/HTML pipelines preserve action tables with citation links and empty cells", async () => {
    const schema = BlockNoteSchema.create();
    assert.equal(schema.blockSchema.table.content, "table");

    const markdown = [
      "**Action items**",
      "",
      "| Task | Owner | Due |",
      "| --- | --- | --- |",
      "| Send the budget [00:01:18](#clawscribe-source-abc123) | Dana | 2026-12-07 |",
      "| Compare A \\| B [00:02:37](#clawscribe-source-def456) | | |",
    ].join("\n");

    const parsedHtml = await markdownToHTML(markdown);
    assert.match(parsedHtml, /<table>[\s\S]*<thead>[\s\S]*<th>Task<\/th>[\s\S]*<th>Owner<\/th>[\s\S]*<th>Due<\/th>/);
    assert.match(parsedHtml, /<td>Send the budget <a href="#clawscribe-source-abc123">00:01:18<\/a><\/td>\s*<td>Dana<\/td>\s*<td>2026-12-07<\/td>/);
    assert.match(parsedHtml, /<td>Compare A \| B <a href="#clawscribe-source-def456">00:02:37<\/a><\/td>\s*<td><\/td>\s*<td><\/td>/);

    // BlockNote serializes each table cell with a nested <p> and passes escaped non-code pipes via blocksToMarkdownSafely.
    const blockNoteExportedHtml = [
      "<p><strong>Action items</strong></p>",
      "<table><tr><th><p>Task</p></th><th><p>Owner</p></th><th><p>Due</p></th></tr>",
      '<tr><td><p>Send the budget <a href="#clawscribe-source-abc123">00:01:18</a></p></td><td><p>Dana</p></td><td><p>2026-12-07</p></td></tr>',
      '<tr><td><p>Compare A \\| B and <code>x | y</code> <a href="#clawscribe-source-def456">00:02:37</a></p></td><td><p></p></td><td><p></p></td></tr></table>',
    ].join("");
    const roundTrippedMarkdown = cleanHTMLToMarkdown(blockNoteExportedHtml);
    assert.match(roundTrippedMarkdown, /^\*\*Action items\*\*/);
    assert.match(roundTrippedMarkdown, /\|\s*Task\s*\|\s*Owner\s*\|\s*Due\s*\|/);
    assert.match(roundTrippedMarkdown, /\|\s*Send the budget \[00:01:18\]\(#clawscribe-source-abc123\)\s*\|\s*Dana\s*\|\s*2026-12-07\s*\|/);
    assert.match(roundTrippedMarkdown, /\|\s*Compare A \\\| B and `x \\\| y` \[00:02:37\]\(#clawscribe-source-def456\)\s*\|\s*\|\s*\|/);

    const reparsedHtml = await markdownToHTML(roundTrippedMarkdown);
    assert.match(reparsedHtml, /<td>Compare A \| B and <code>x \| y<\/code> <a href="#clawscribe-source-def456">00:02:37<\/a><\/td>\s*<td><\/td>\s*<td><\/td>/);
  });
});
