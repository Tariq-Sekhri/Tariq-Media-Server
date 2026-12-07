const assert = require('node:assert/strict');
const test = require('node:test');
const { load } = require('./load-ts.cjs');
const { endingSkipAdvancesEpisode } = load('app/lib/skip-action.ts');
const fs = require('node:fs');
const vm = require('node:vm');
const ts = require('typescript');

// Exercise the player's actual click handler, including completion and the
// fallback when the queue has no next episode.
const page = fs.readFileSync('app/watch/page.tsx', 'utf8');
const handler = page.slice(page.indexOf('  const skipSegment ='), page.indexOf('  const seekPreviewUrl ='));
function clickSkip(kind, overrides = {}) {
  const calls = [];
  const context = {
    details: { imdbId: 'tt2098220', folder: 'TV/Hunter x Hunter' },
    nextQueueItem: { name: 'Episode 6' },
    backgroundAudioRef: { current: null }, videoRef: { current: {} },
    isShowWatch: () => true, endingSkipAdvancesEpisode,
    saveProgress: (_, completed) => calls.push(['saved', completed]),
    reportPlayback: (event) => calls.push(['activity', event]),
    goToQueueItem: (item, completed) => calls.push(['next', item.name, completed]),
    seekTo: (time) => calls.push(['seek', time]),
    ...overrides,
  };
  vm.runInNewContext(ts.transpileModule(handler + '\nskipSegment({kind: ' + JSON.stringify(kind) + ', end: 1400});', {}).outputText, context);
  return calls;
}

test('clicking the ending skip completes the current episode and starts the queued next episode', () => {
  assert.deepEqual(clickSkip('credits'), [['saved', true], ['activity', 'completed'], ['next', 'Episode 6', true]]);
  assert.deepEqual(clickSkip('preview'), [['saved', true], ['activity', 'completed'], ['next', 'Episode 6', true]]);
});

test('opening skips, other shows, movies, and the finale keep normal segment seeking', () => {
  assert.deepEqual(clickSkip('intro'), [['seek', 1400]]);
  assert.deepEqual(clickSkip('credits', { nextQueueItem: null }), [['seek', 1400]]);
  assert.deepEqual(clickSkip('credits', { isShowWatch: () => false }), [['seek', 1400]]);
  assert.deepEqual(clickSkip('credits', { details: { folder: 'TV/Another Show' } }), [['seek', 1400]]);
});

test('Hunter x Hunter ending skips advance, while opening and recap skips stay in the episode', () => {
  const show = { imdbId: 'tt2098220', folder: 'TV/Season 1' };
  assert.equal(endingSkipAdvancesEpisode(show, 'credits'), true);
  assert.equal(endingSkipAdvancesEpisode(show, 'preview'), true);
  assert.equal(endingSkipAdvancesEpisode(show, 'intro'), false);
  assert.equal(endingSkipAdvancesEpisode(show, 'recap'), false);
});

test('series identity works before metadata loads and does not match other shows', () => {
  for (const series of ['TV/Hunter x Hunter', 'TV/Hunter × Hunter (2011)', 'TV\\Hunter X Hunter\\']) {
    assert.equal(endingSkipAdvancesEpisode({ series, folder: 'TV/Season 1' }, 'credits'), true);
  }
  assert.equal(endingSkipAdvancesEpisode({ folder: 'TV/Hunter x Hunter' }, 'credits'), true);
  assert.equal(endingSkipAdvancesEpisode({ series: 'TV/Hunter x Hunter Extras', folder: '' }, 'credits'), false);
  assert.equal(endingSkipAdvancesEpisode({ imdbId: 'tt1234567', series: 'TV/Hunter x Hunter', folder: '' }, 'credits'), false);
  assert.equal(endingSkipAdvancesEpisode({ series: 'TV/Another Show', folder: '' }, 'credits'), false);
  assert.equal(endingSkipAdvancesEpisode({ imdbId: 'tt3198698', folder: 'TV/[Judas] Hunter x Hunter (2011) (Complete Series + Movies) [BD 1080p]/[Judas] Hunter x Hunter (2011) - Episodes 001-148' }, 'credits'), true);
  assert.equal(endingSkipAdvancesEpisode({ folder: 'TV/Hunter x Hunter (1999)' }, 'credits'), false);
});

// Run the real seek and completion handlers with an offset HLS timeline.
// No media ended event is emitted: the skip itself must advance the queue.
function seekEpisode(target, overrides = {}) {
  const calls = [];
  const media = { currentTime: 100, duration: 200, pause: () => calls.push(['pause']) };
  const context = {
    videoRef: { current: media }, backgroundAudioRef: { current: null },
    sourceDurationRef: { current: 1400 }, streamOffsetRef: { current: 1200 },
    duration: 1399, quality: '720', roomSyncActive: false, effectiveLoop: false,
    effectivePreferences: { auto_next_enabled: true }, nextQueueItem: { name: 'Episode 2' },
    setMediaSessionSyncId: () => {},
    setCurrentTime: (time) => calls.push(['time', time]),
    updateLoadingTarget: (time) => calls.push(['loading', time]),
    saveProgress: (_, completed) => calls.push(['saved', completed]),
    reportPlayback: (event) => calls.push(['activity', event]),
    goToQueueItem: (item, completed) => calls.push(['next', item?.name, completed]),
    changeQuality: (...args) => calls.push(['transcode', ...args]),
    hlsRef: { current: { startLoad: (time) => calls.push(['load', time]) } },
    timeIsBuffered: () => true,
    ...overrides,
  };
  const seek = page.slice(page.indexOf('  const seekTo ='), page.indexOf('  const updateBufferedRanges ='));
  const complete = page.slice(page.indexOf('  const completePlayback ='), page.indexOf('  const handlePlaybackEnded ='));
  vm.runInNewContext(ts.transpileModule(seek + complete + `\nseekTo(${target});`, {}).outputText, context);
  return { calls, media };
}

test('seeking to or past the episode end completes and advances without requesting an end-of-file stream', () => {
  for (const target of [1400, 1410]) {
    assert.deepEqual(seekEpisode(target).calls, [
      ['pause'], ['loading', null], ['time', 1400],
      ['saved', true], ['activity', 'completed'], ['next', 'Episode 2', true],
    ]);
  }
});

test('an end skip also completes background audio and respects disabled auto-next', () => {
  let paused = false;
  const audio = { pause: () => { paused = true; } };
  const { calls } = seekEpisode(1400, {
    backgroundAudioRef: { current: audio }, effectivePreferences: { auto_next_enabled: false },
  });
  assert.equal(paused, true);
  assert.deepEqual(calls, [['loading', null], ['time', 1400], ['saved', true], ['activity', 'completed']]);
});

test('ordinary skips retain the offset timeline and looping returns to the beginning', () => {
  const ordinary = seekEpisode(1350);
  assert.equal(ordinary.media.currentTime, 150);
  assert.deepEqual(ordinary.calls, [['loading', null], ['load', 150], ['time', 1350]]);
  assert.deepEqual(seekEpisode(1400, { effectiveLoop: true }).calls, [
    ['loading', 0], ['transcode', '720', 0, true], ['time', 0],
  ]);
});
