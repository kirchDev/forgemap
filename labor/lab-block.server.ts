import { writeSync } from 'node:fs';
import { threadId } from 'node:worker_threads';

/** Lab only: one page starts to render and waits for something that never comes. Nothing holds the thread. */
export default defineNuxtPlugin(async () => {
  const route = useRequestURL().pathname;
  if (route !== process.env.LAB_BLOCK) return;
  writeSync(1, `LAB ${new Date().toISOString()} thread ${threadId} ${route} starts\n`);
  await new Promise(() => {});
  writeSync(1, `LAB ${route} ends\n`);
});
