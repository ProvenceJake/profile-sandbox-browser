import assert from 'node:assert/strict';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {startBrowser} from '../probes/chrome.mjs';
import {startFixture} from '../probes/fixtures.mjs';

const directory = await mkdtemp(join(tmpdir(), 'harbor-title-'));
const site = await startFixture('local');
let browser;
try {
  const binary = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
  browser = await startBrowser(binary, directory, site.port, 'UTC', 'en-US');
  const {targetId} = await browser.call('Target.createTarget', {url:'about:blank'});
  const {sessionId} = await browser.call('Target.attachToTarget', {targetId, flatten:true});
  await browser.call('Page.enable', {}, sessionId);
  const source = await readFile(new URL('../src-tauri/src/window-title.js', import.meta.url), 'utf8');
  await browser.call('Page.addScriptToEvaluateOnNewDocument', {
    source: source.replace('PROFILE_NAME', JSON.stringify('Local test')),
    worldName: 'Profile Harbor title'
  }, sessionId);
  await browser.call('Page.navigate', {url:'http://localhost:' + site.port}, sessionId);
  for (let i = 0; i < 100; i++) {
    if (await browser.evaluate(sessionId, "typeof probe !== 'undefined' && document.readyState === 'complete'")) break;
    await delay(50);
  }
  assert.equal(await browser.evaluate(sessionId, 'document.title'), '[Local test] Profile probe');
  const {resets, title} = await browser.evaluate(sessionId, 'probe.checkTitleUpdates()');
  assert.ok(resets <= 1, 'Page had to restore its title ' + resets + ' times in one event-loop turn');
  assert.equal(title, '[Local test] Settings');
  console.log('PASS local page regained its event loop after ' + resets + ' title reset(s); normal title updates kept their prefix');
} finally {
  try { await browser?.close(); } finally {
    await site.close();
    await rm(directory, {recursive:true, force:true});
  }
}
