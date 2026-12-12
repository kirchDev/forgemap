import assert from 'node:assert/strict';
import { globSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const docs = fileURLToPath(new URL('../docs/', import.meta.url));
const comparisonBlock =
  /^[ \t]*::comparison\b[^\n]*\n([\s\S]*?)^[ \t]*::[ \t]*\r?$/gm;

test('every Partly comparison cell has a hover note', () => {
  const missingNotes = [];

  for (const file of globSync('**/*.md', { cwd: docs }).sort()) {
    const markdown = readFileSync(join(docs, file), 'utf8');

    for (const block of markdown.matchAll(comparisonBlock)) {
      const firstLine = markdown.slice(0, block.index).split('\n').length + 1;
      for (const [index, row] of block[1].split('\n').entries()) {
        if (!row.trimStart().startsWith('|')) continue;

        for (const [column, value] of row
          .split(/(?<!\\)\|/)
          .slice(1)
          .entries()) {
          const cell = value.trim();
          if (!/^:partly(?![\w:-])/.test(cell)) continue;
          if (/^:partly\[(.*)\]$/.exec(cell)?.[1].trim()) continue;

          missingNotes.push(
            `${file}:${firstLine + index} (column ${column + 1})`
          );
        }
      }
    }
  }

  assert.deepEqual(
    missingNotes,
    [],
    'Partly cells require a non-empty hover note'
  );
});
