import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { resolveLatestRefs } from '@kirchdev/duxt/integration';
import {
  duxtSourceManifest,
  refIsTag,
  refName
} from '@kirchdev/duxt/sources-resolve';
import { drawsCard, readSource, takePart } from '../parts';

const [discovered] = resolveLatestRefs([
  {
    repo: 'kirchDev/forgemap',
    path: 'docs',
    generated: [
      {
        type: 'changelog',
        path: 'CHANGELOG.md',
        label: 'Releases',
        navigation: 'navigation'
      }
    ],
    releases: { select: 'line' },
    refs: [{ branch: 'main', status: 'upcoming' }]
  }
]);

// v0.10.0 was the first tag with a docs/ tree. Earlier tags have no pages
// to publish, and an empty collection fails duxt's site checks.
const { releases, refs = [], releaseAliases = {}, ...source } = discovered!;
const lines = refs.filter(
  (ref) => !refIsTag(ref) || !/^v0\.[0-9]\./.test(refName(ref))
);
const [current] = lines;

const part = readSource(process.env.DOCS_SOURCE)!;
const { refs: publishableRefs, releaseAliases: publishedAliases } = takePart(
  lines,
  releaseAliases,
  part
);

const releaseSources = [
  { ...source, refs: publishableRefs, releaseAliases: publishedAliases }
];
const directory = new URL('../../.data/forgemap/', import.meta.url);
mkdirSync(directory, { recursive: true });
writeFileSync(
  new URL('release-sources.json', directory),
  JSON.stringify(releaseSources)
);

// Before forgemap.dev, these links pointed outside docs/ in the GitHub tree.
// Keep them on the tagged files when publishing those immutable versions.
const archiveRefs = new Map(
  duxtSourceManifest(releaseSources)
    .filter(({ ref }) => ref && /^v0\.(?:1\d|2[0-7])\./.test(ref))
    .map(({ collection, ref }) => [collection, ref])
);
const repositoryFiles = new Set([
  '.github/workflows/binaries.yml',
  '.github/workflows/release.yml',
  'Cargo.toml',
  'README.md',
  'install.sh',
  'npm/forgemap.mjs',
  'release-please-config.json',
  'rust-toolchain.toml',
  'rust/PARITY.md',
  'skills/forgemap/SKILL.md'
]);
const relativeFileLink = /(\]\(|^\[[^\]\n]+\]:[ \t]+)(?:\.\.\/)+([^#)\s]+)/gm;
// These versions link the release-please config on main, which bumpthis.toml
// replaced after v0.27.
const releasePleaseConfig = '/blob/main/release-please-config.json';
const parityReportRef = '71995e64b9b9a04abbf562827c82dd0aecb2ded8';

// Workers serves the generated files directly. Export the same tag aliases
// that duxt's server middleware uses so Cloudflare can answer with a 301.
const aliases = publishableRefs.flatMap((ref) => {
  if (typeof ref !== 'object' || !('tag' in ref) || !ref.label) return [];
  const to = ref === current ? '' : `/${ref.label}`;
  return publishedAliases[ref.tag]!.map((tag) => ({ from: `/${tag}`, to }));
});
const redirects = [
  ...aliases.map(({ from, to }) => `${from} ${to || '/'} 301`),
  ...aliases.map(({ from, to }) => `${from}/* ${to}/:splat 301`)
];

export default defineNuxtConfig({
  appConfig: { duxt: { version: current && refName(current) } },
  hooks: {
    'content:file:beforeParse'({ file, collection }) {
      const ref = archiveRefs.get(collection.name);
      if (!ref) return;
      file.body = file.body.replace(relativeFileLink, (link, lead, path) => {
        if (!repositoryFiles.has(path)) return link;
        const revision = path === 'rust/PARITY.md' ? parityReportRef : ref;
        return `${lead}https://github.com/${source.repo}/blob/${revision}/${path}`;
      });
      file.body = file.body.replaceAll(
        releasePleaseConfig,
        releasePleaseConfig.replace('main', ref)
      );
    },
    'nitro:init'(nitro) {
      if (part.parts > 1) {
        // No other part has the pages of these versions, nor their cards.
        const own = publishableRefs
          .filter((ref) => ref !== current)
          .map((ref) => (typeof ref === 'object' && ref.label) || refName(ref));
        nitro.hooks.hook('prerender:generate', ({ route, contents }) => {
          if (own.includes(route.split('/')[1]!)) return;
          const [card] = contents?.match(/\/_og\/[^"\s]+/) ?? [];
          if (card && !drawsCard(card, part))
            nitro.options.prerender.ignore.push(card);
        });
      }
      nitro.hooks.hook('prerender:done', () => {
        writeFileSync(
          join(nitro.options.output.publicDir, '_redirects'),
          `${redirects.join('\n')}\n`
        );
      });
    }
  }
});
