import { readdirSync, readFileSync } from 'node:fs';
import { defineNuxtConfig } from 'nuxt/config';

// What the site publishes: the release lines when DOCS_SOURCE=releases, the
// pages of this checkout otherwise. A layer each, because Content reads the
// sources at build time and the browser reads the same file without `process`.
const released = process.env.DOCS_SOURCE === 'releases';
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
  icon: { provider: 'none', clientBundle: { icons: [...icons] } },
  app: {
    head: {
      link: [{ rel: 'icon', type: 'image/svg+xml', href: '/favicon.svg' }]
    }
  },
  hooks: {
    'nitro:init'(nitro) {
      if (!nitro.options.static) return;

      // Include redirects that the crawler cannot discover from current links.
      nitro.hooks.hook('prerender:routes', (routes) => {
        for (const [path, rule] of Object.entries(nitro.options.routeRules)) {
          if (rule.redirect && !/[*:]/.test(path)) routes.add(path);
        }
      });
    }
  },
  nitro: {
    // The social images time out when too many pages render at once.
    prerender: { concurrency: 4 }
  }
});
