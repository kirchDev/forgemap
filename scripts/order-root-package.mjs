import { readFileSync, writeFileSync } from 'node:fs';
import { format } from 'oxfmt';

const file = 'package.json';
const source = readFileSync(file, 'utf8');
const manifest = JSON.parse(source);
if (manifest.private !== true || !Object.hasOwn(manifest, 'type')) {
  throw new Error('The root package must be private and declare its type.');
}

// Keep Oxfmt's package order (including nested fields), with one exception:
// placing private after type leaves the release-owned version line mergeable.
const { code, errors } = await format(file, source);
if (errors.length) throw new Error(errors.map((e) => e.message).join('\n'));
const { private: isPrivate, ...sorted } = JSON.parse(code);
const entries = Object.entries(sorted);
entries.splice(entries.findIndex(([key]) => key === 'type') + 1, 0, [
  'private',
  isPrivate
]);
const ordered = Object.fromEntries(entries);
if (JSON.stringify(manifest) !== JSON.stringify(ordered)) {
  if (!process.argv.includes('--write')) {
    throw new Error(
      'Root package fields are out of order. Run pnpm format:fix.'
    );
  }
  // The format command and staged hook both finish with Oxfmt on the full file.
  writeFileSync(file, JSON.stringify(ordered, null, 2) + '\n');
}
