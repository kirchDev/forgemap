import { writeSync } from 'node:fs';
// Nuxt replaces the global one on the server with a function that does nothing.
import { setInterval } from 'node:timers';
import { threadId } from 'node:worker_threads';

/** Lab only: one page starts to render and never ends. */
export default defineNuxtPlugin(async () => {
  const route = useRequestURL().pathname;
  if (route !== process.env.LAB_BLOCK) return;
  const start = Date.now();
  const log = (text: string) =>
    writeSync(1, `LAB ${new Date().toISOString()} thread ${threadId} ${route} ${text}\n`);
  log('starts');
  setInterval(() => log(`still waits after ${Math.round((Date.now() - start) / 1000)} s`), 10_000);
  await new Promise(() => {});
  log('ends');
});
