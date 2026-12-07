import type { Block } from "@blocknote/core";

interface MarkdownCapableEditor {
  blocksToMarkdownLossy: (blocks: Block[]) => Promise<string>;
}

interface MarkdownConversionOptions {
  source: string;
  fallbackMarkdown?: string;
}

interface MarkdownConversionResult {
  markdown?: string;
  ok: boolean;
}

function escapeTablePipeText(text: string): string {
  return text.replace(/(\\*)\|/g, (_, slashes: string) => `${slashes}${slashes}\\|`);
}

function escapeInlinePipes(items: unknown[]): [unknown[], boolean] {
  let changed = false;
  const next = items.map((item) => {
    if (typeof item === "string") {
      if (!item.includes("|")) return item;
      changed = true;
      return escapeTablePipeText(item);
    }
    if (!item || typeof item !== "object") return item;
    const node = item as Record<string, unknown>;
    if (node.type === "text" && typeof node.text === "string") {
      const styles = node.styles as Record<string, unknown> | undefined;
      if (styles?.code || !node.text.includes("|")) return item;
      changed = true;
      return { ...node, text: escapeTablePipeText(node.text) };
    }
    if (node.type === "link" && typeof node.content === "string") {
      if (!node.content.includes("|")) return item;
      changed = true;
      return { ...node, content: escapeTablePipeText(node.content) };
    }
    if (node.type === "link" && Array.isArray(node.content)) {
      const [content, innerChanged] = escapeInlinePipes(node.content);
      if (!innerChanged) return item;
      changed = true;
      return { ...node, content };
    }
    return item;
  });
  return [changed ? next : items, changed];
}

function escapeTableCell(cell: unknown): [unknown, boolean] {
  if (typeof cell === "string") {
    if (!cell.includes("|")) return [cell, false];
    return [escapeTablePipeText(cell), true];
  }
  if (Array.isArray(cell)) return escapeInlinePipes(cell);
  if (cell && typeof cell === "object") {
    const obj = cell as Record<string, unknown>;
    if (Array.isArray(obj.content)) {
      const [content, changed] = escapeInlinePipes(obj.content);
      return [changed ? { ...obj, content } : cell, changed];
    }
    if (typeof obj.content === "string" && obj.content.includes("|")) {
      return [{ ...obj, content: escapeTablePipeText(obj.content) }, true];
    }
  }
  return [cell, false];
}

/**
 * BlockNote 0.36 overrides remark-stringify's text handler (`text: n => n.value`),
 * bypassing remark-gfm's table-cell pipe escaping for non-code text spans.
 * Escape literal pipes in table cells before serialization so saved Markdown
 * keeps the intended column structure without mutating caller blocks.
 */
export function escapeTableCellPipes(blocks: Block[]): Block[] {
  let anyChanged = false;
  const next = blocks.map((block) => {
    let blockChanged = false;
    let content = block.content as unknown;
    if (block.type === "table" && content && typeof content === "object") {
      const table = content as Record<string, unknown>;
      if (table.type === "tableContent" && Array.isArray(table.rows)) {
        let rowsChanged = false;
        const rows = table.rows.map((row) => {
          if (!row || typeof row !== "object") return row;
          const record = row as Record<string, unknown>;
          if (!Array.isArray(record.cells)) return row;
          let cellsChanged = false;
          const cells = record.cells.map((cell) => {
            const [escaped, cellChanged] = escapeTableCell(cell);
            if (cellChanged) cellsChanged = true;
            return escaped;
          });
          if (!cellsChanged) return row;
          rowsChanged = true;
          return { ...record, cells };
        });
        if (rowsChanged) {
          content = { ...table, rows };
          blockChanged = true;
        }
      }
    }
    let children = block.children;
    if (Array.isArray(children) && children.length > 0) {
      const escapedChildren = escapeTableCellPipes(children);
      if (escapedChildren !== children) {
        children = escapedChildren;
        blockChanged = true;
      }
    }
    if (!blockChanged) return block;
    anyChanged = true;
    return { ...block, content, children } as Block;
  });
  return anyChanged ? next : blocks;
}

export async function blocksToMarkdownSafely(
  editor: MarkdownCapableEditor,
  blocks: Block[],
  options: MarkdownConversionOptions,
): Promise<MarkdownConversionResult> {
  try {
    return {
      markdown: await editor.blocksToMarkdownLossy(escapeTableCellPipes(blocks)),
      ok: true,
    };
  } catch {
    console.error("Failed to convert BlockNote blocks to markdown", {
      source: options.source,
      blocksCount: blocks.length,
    });

    return {
      markdown: options.fallbackMarkdown,
      ok: false,
    };
  }
}
