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
    window.__TAURI_INTERNALS__.invoke = async (command, args = {}) => {
      if (command === 'set_torrents_enabled') {
        torrentsEnabled = args.enabled;
        localStorage.setItem('test-torrents-enabled', JSON.stringify(torrentsEnabled));
        return;
      }
      if (command === 'save_settings') ({ torrentEndpoint } = args.settings);
      if (command === 'get_snapshot' || command === 'save_settings') {
        const snapshot = await native(command, args);
        return { ...snapshot, transfers, settings: { ...snapshot.settings, torrentsEnabled, torrentEndpoint } };
      }
      if (command === 'search_torrents') {
        window.lastTorrentEndpoint = torrentEndpoint;
        return [{ fileId, name: 'Fixture album', size: 1024, seeders: 9, uploader: 'Music' }];
      }
      if (command === 'request_network_download' && args.fileId === fileId) {
        transfers = [{ id: -1, fileId, filename: 'Fixture album', size: 1024, progress: 45, status: 'Downloading via BitTorrent', speed: '1 MiB/s', destination: '' }];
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
  await page.getByLabel('Torrent API endpoint').fill('https://mirror.example/q.php');
  await page.getByRole('button', { name: 'Apply', exact: true }).click();
  await page.locator('.tool-button').filter({ hasText: /Search$/ }).click();
  await expect(checkbox).not.toBeChecked();
  await checkbox.check();
  await page.locator('#search-query').fill('fixture');
  await page.locator('.search-button').click();
  const result = page.locator('.search-results-table tr').filter({ hasText: 'Fixture album' });
  await expect(result).toContainText('☠');
  expect(await page.evaluate(() => window.lastTorrentEndpoint)).toBe('https://mirror.example/q.php');
  await result.click();
  await page.getByRole('button', { name: '⇩ Download', exact: true }).click();
  await page.locator('.tool-button').filter({ hasText: /Downloads$/ }).click();
  await expect(page.locator('.download-table .progress.torrent-progress')).toHaveText('45%');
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
