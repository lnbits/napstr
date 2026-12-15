import { test, expect } from '@playwright/test';
import { mockNative } from './helpers/native.mjs';

test('persistent search checkbox, custom endpoint, torrent result and download queue', async ({ page }) => {
  await mockNative(page, { app: 'napstr' });
  await page.addInitScript(() => {
    const native = window.__TAURI_INTERNALS__.invoke;
    const fileId = 'btih:' + 'a'.repeat(40);
    let torrentsEnabled = JSON.parse(localStorage.getItem('test-torrents-enabled')) ?? true;
    let torrentEndpoint = 'https://apibay.org/q.php';
    let transfers = [];
    let torrentSeeding = true;
    window.__TAURI_INTERNALS__.invoke = async (command, args = {}) => {
      if (command === 'set_torrents_enabled') {
        torrentsEnabled = args.enabled;
        localStorage.setItem('test-torrents-enabled', JSON.stringify(torrentsEnabled));
        return;
      }
      if (command === 'save_settings') ({ torrentEndpoint, torrentSeeding } = args.settings);
      if (command === 'get_snapshot' || command === 'save_settings') {
        const snapshot = await native(command, args);
        return { ...snapshot, transfers, settings: { ...snapshot.settings, torrentsEnabled, torrentEndpoint, torrentSeeding } };
      }
      if (command === 'search_torrents') {
        window.lastTorrentEndpoint = torrentEndpoint;
        return [{ fileId, name: 'Fixture album', size: 1024, seeders: 9, uploader: 'Music' }];
      }
      if (command === 'torrent_tracks') window.previewRequests = (window.previewRequests ?? 0) + 1;
      if (command === 'torrent_tracks') return [
        { index: 1, path: 'Disc 1/First.flac', size: 512, localId: null },
        { index: 3, path: 'Disc 2/Second.flac', size: 512, localId: null }
      ];
      if (command === 'request_network_download' && args.fileId.startsWith(fileId)) {
        window.requestedTorrent = args.fileId;
        transfers = [{ id: -1, fileId: args.fileId, filename: 'Second.flac', size: 1024, progress: 0, status: 'Finding torrent peers', speed: 'Connecting… 3/13', destination: '' }];
        return 'request';
      }
      if (command === 'get_transfers') return transfers;
      if (command === 'resolve_catalogue_user') return [];
      return native(command, args);
    };
  });
  await page.goto('http://127.0.0.1:15173');
  const checkbox = page.getByRole('checkbox', { name: '(inc torrents)', exact: true });
  await expect(checkbox).toBeChecked();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.locator('#search-query + label')).toContainText('(inc torrents)');
  await page.locator('#search-query').fill('fixture');
  await page.locator('.search-button').click();
  await expect(page.locator('.search-results-table tr').filter({ hasText: 'Fixture album' })).toContainText('☠');
  expect(await page.evaluate(() => window.lastTorrentEndpoint)).toBe('https://apibay.org/q.php');
  await checkbox.uncheck();
  await expect(page.locator('.search-results-table tr').filter({ hasText: 'Fixture album' })).toHaveCount(0);
  await page.reload();
  await expect(checkbox).not.toBeChecked();
  await page.locator('#search-query').fill('fixture');
  await page.locator('.search-button').click();
  await expect(page.locator('.search-button')).toBeEnabled();
  await expect(page.locator('.search-results-table tr').filter({ hasText: 'Fixture album' })).toHaveCount(0);
  expect(await page.evaluate(() => window.lastTorrentEndpoint)).toBeUndefined();
  await page.locator('.tool-button').filter({ hasText: /Settings$/ }).click();
  await expect(page.getByLabel('Seed completed torrents while they are in the download queue')).toBeChecked();
  await page.getByLabel('Seed completed torrents while they are in the download queue').uncheck();
  await page.getByLabel('Torrent search API URL').fill('https://mirror.example/q.php');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await page.locator('.tool-button').filter({ hasText: /Search$/ }).click();
  await expect(checkbox).not.toBeChecked();
  await checkbox.check();
  await page.locator('#search-query').fill('fixture');
  await page.locator('.search-button').click();
  const result = page.locator('.search-results-table tr').filter({ hasText: 'Fixture album' });
  await expect(result).toContainText('☠');
  expect(await page.evaluate(() => window.lastTorrentEndpoint)).toBe('https://mirror.example/q.php');
  expect(await page.evaluate(() => window.previewRequests ?? 0)).toBe(0);
  await result.click();
  await expect(page.getByRole('button', { name: '⇩ Download album' })).toBeEnabled();
  await expect(page.locator('.album-track')).toHaveCount(2);
  await page.locator('.album-track').filter({hasText:'Second.flac'}).getByRole('button').click();
  expect(await page.evaluate(() => window.requestedTorrent)).toBe('btih:' + 'a'.repeat(40) + '/3');
  await page.locator('.tool-button').filter({ hasText: /Downloads$/ }).click();
  await expect(page.locator('.download-table .progress.torrent-progress')).toHaveText('0%');
  await expect(page.locator('.download-table')).toContainText('Connecting… 3/13');
  await page.locator('.tool-button').filter({ hasText: /Settings$/ }).click();
  await expect(page.getByLabel('Seed completed torrents while they are in the download queue')).not.toBeChecked();
});

test('Napstrfy requests a host torrent and receives its playable library track', async ({ page }) => {
  await mockNative(page);
  await page.addInitScript(() => {
    const native = window.__TAURI_INTERNALS__.invoke;
    const fileId = 'btih:' + 'b'.repeat(40);
    const torrent = { fileId, filename: 'Fixture album', title: 'Fixture album', artist: 'Uploader',
      album: '', format: 'BitTorrent', mime: '', size: 1024, tags: '', local: false, sources: [] };
    const completedTrack = { ...torrent, fileId: 'c'.repeat(64), title: 'First track', filename: 'first.wav',
      artist: 'Artist', format: 'WAV', mime: 'audio/wav', local: true };
    window.__TAURI_INTERNALS__.invoke = async (command, args = {}) => {
      if (command === 'remote_search') return [torrent];
      if (command === 'remote_download') {
        window.torrentRequest = args;
        return 'queued';
      }
      if (command === 'remote_transfers') return [{ id: '1', fileId, filename: torrent.filename, size: 1024,
        speed: '', progress: 100, status: 'Verified · Complete', completedTrack }];
      return native(command, args);
    };
  });
  await page.goto('http://127.0.0.1:15174');
  const search = page.getByRole('textbox', { name: 'Search tracks' });
  await search.fill('fixture');
  await search.press('Enter');
  const torrent = page.locator('.track-open').filter({ hasText: '☠ Fixture album' });
  await torrent.click();
  expect(await page.evaluate(() => window.torrentRequest)).toEqual({
    fileId: 'btih:' + 'b'.repeat(40), sourcePubkeys: [], destinationFolder: null
  });
  await expect(page.locator('.track-row:not(.remote) strong').filter({ hasText: 'First track' })).toBeVisible();
});

test('VPN loss disables torrent search and reconnect restores the saved choice', async ({ page }) => {
  await mockNative(page, { app: 'napstr' });
  await page.addInitScript(() => {
    window.vpn = false;
    const native = window.__TAURI_INTERNALS__.invoke;
    window.__TAURI_INTERNALS__.invoke = (cmd, args) => cmd === 'torrent_network_available' ? window.vpn : native(cmd, args);
  });
  await page.goto('http://127.0.0.1:15173');
  const checkbox = page.getByRole('checkbox', { name: '(inc torrents)', exact: true });
  await expect(checkbox).toBeDisabled();
  await expect(checkbox).not.toBeChecked();
  await page.locator('#search-query').fill('album');
  await page.locator('.search-button').click();
  expect(await page.evaluate(() => window.calls.some(call => call.cmd === 'search_torrents'))).toBe(false);
  await page.evaluate(() => { window.vpn = true; });
  await expect(checkbox).toBeEnabled();
  await expect(checkbox).toBeChecked();
  await checkbox.uncheck();
  await page.evaluate(() => { window.vpn = false; });
  await expect(checkbox).toBeDisabled();
  await page.evaluate(() => { window.vpn = true; });
  await expect(checkbox).toBeEnabled();
  await expect(checkbox).not.toBeChecked();
});

test('VPN bypass takes effect on save, survives restart, and can be turned off', async ({ page }) => {
  await mockNative(page, { app: 'napstr' });
  await page.addInitScript(() => {
    const native = window.__TAURI_INTERNALS__.invoke;
    window.__TAURI_INTERNALS__.invoke = async (command, args) => {
      if (command === 'save_settings') localStorage.setItem('bypass', JSON.stringify(args.settings.torrentBypassVpn));
      const bypass = localStorage.getItem('bypass') === 'true';
      if (command === 'torrent_network_available') return bypass;
      const response = await native(command, args);
      if (command === 'get_snapshot' || command === 'save_settings') response.settings.torrentBypassVpn = bypass;
      return response;
    };
  });

  await page.goto('http://127.0.0.1:15173');
  const include = page.getByLabel('(inc torrents)', { exact: true });
  const bypass = page.getByLabel('Bypass VPN check', { exact: true });
  const settings = page.locator('.tool-button').filter({ hasText: /Settings$/ });
  const search = page.locator('.tool-button').filter({ hasText: /Search$/ });
  const save = page.getByRole('button', { name: 'Save changes' });
  await expect(include).toBeDisabled();
  await settings.click();
  await expect(bypass).not.toBeChecked();
  await bypass.check();
  await page.getByRole('button', { name: 'Discard changes' }).click();
  await expect(bypass).not.toBeChecked();
  await bypass.check();
  await save.click();
  await search.click();
  await expect(include).toBeChecked();
  await page.reload();
  await expect(include).toBeEnabled();
  await settings.click();
  await expect(bypass).toBeChecked();
  await bypass.uncheck();
  await save.click();
  await search.click();
  await expect(include).toBeDisabled();
});
