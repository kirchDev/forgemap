import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { resolveLatestRefs } from '@kirchdev/duxt/integration';
import { refIsTag, refName } from '@kirchdev/duxt/sources-resolve';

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
const publishableRefs = refs.filter(
  (ref) => !refIsTag(ref) || !/^v0\.[0-9]\./.test(refName(ref))
);
const [current] = publishableRefs;
const publishedAliases = Object.fromEntries(
  publishableRefs.filter(refIsTag).map((ref) => {
    const tag = refName(ref);
    return [tag, releaseAliases[tag] ?? []];
  })
);

const directory = new URL('../../.data/forgemap/', import.meta.url);
mkdirSync(directory, { recursive: true });
writeFileSync(
  new URL('release-sources.json', directory),
  JSON.stringify([
    { ...source, refs: publishableRefs, releaseAliases: publishedAliases }
  ])
);

// Workers serves the generated files directly. Export the same tag aliases
// that duxt's server middleware uses so Cloudflare can answer with a 301.
const redirects = publishableRefs.flatMap((ref) => {
  if (typeof ref !== 'object' || !('tag' in ref) || !ref.label) return [];
  const target = ref === current ? '' : `/${ref.label}`;
  return publishedAliases[ref.tag]!.flatMap((tag) => [
    `/${tag} ${target || '/'} 301`,
    `/${tag}/* ${target}/:splat 301`
  ]);
});

export default defineNuxtConfig({
  appConfig: { duxt: { version: current && refName(current) } },
  hooks: {
    'nitro:init'(nitro) {
      nitro.hooks.hook('prerender:done', () => {
        writeFileSync(
          join(nitro.options.output.publicDir, '_redirects'),
          `${redirects.join('\n')}\n`
        );
      });
    }
  }
});
