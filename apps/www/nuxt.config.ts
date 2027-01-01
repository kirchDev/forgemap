import { readdirSync, readFileSync } from 'node:fs';
import { defineNuxtConfig } from 'nuxt/config';
import { readSource } from './sources/parts';

// What the site publishes: the release lines when DOCS_SOURCE=releases, the
// pages of this checkout otherwise. A layer each, because Content reads the
// sources at build time and the browser reads the same file without `process`.
const released = readSource(process.env.DOCS_SOURCE) !== undefined;
const sources = released ? './sources/releases' : './sources/checkout';

// Every icon is put into the site, and `provider: 'none'` below forbids asking for
// more. A static site has no server for them, so readers would load the missing
// ones from api.iconify.design. See also app/plugins/icons.server.ts.
const icons = new Set<string>();
for (const folder of ['../../docs/', './node_modules/@kirchdev/duxt/app/']) {
  const base = new URL(folder, import.meta.url);
  for (const file of readdirSync(base, { recursive: true, encoding: 'utf8' })) {
    if (!/\.(md|yml|ts|vue)$/.test(file)) continue;
    const text = readFileSync(new URL(file, base), 'utf8');
    for (const [icon] of text.matchAll(
      /\b(?:lucide|simple-icons|vscode-icons):[a-z0-9-]+/g
    ))
      icons.add(icon);
  }
}

export default defineNuxtConfig({
  extends: ['@kirchdev/duxt', sources],
  compatibilityDate: '2026-09-02',
  css: ['~/assets/css/site.css'],
  appConfig: released ? {} : { duxt: { version: 'main' } },
  i18n: { baseUrl: 'https://forgemap.dev' },
  ogImage: {
    // Only enable the persistent card cache where CI isolates build inputs.
    buildCache: process.env.FORGEMAP_OG_CACHE === 'true',
    // The keys cover every input, so a card stays valid for longer than the
    // default of three days. A quiet week on main would rerender them all.
    cacheMaxAgeSeconds: 30 * 24 * 60 * 60
  },
  icon: { provider: 'none', clientBundle: { icons: [...icons] } },
  app: {
    head: {
      link: [{ rel: 'icon', type: 'image/svg+xml', href: '/favicon.svg' }]
    }
  },
  nitro: {
    // The social images time out when too many pages render at once.
    prerender: { concurrency: 4 }
  }
});

// Lab with two pull requests, step 1. Only the website reads this file.
