'use strict';

const $ = id => document.getElementById(id);
const languages = {
  zh: ['中文', '早上好，阳光穿过树叶，落在窗边的书桌上。'],
  en: ['英语', 'Good morning. Sunlight filters through the leaves onto the desk by the window.'],
  ja: ['日语', 'おはようございます。木の葉の間から日差しが差し込み、窓辺の机を照らしています。'],
};
const voice = document.body.dataset.voice;

const session = new AbortController();

async function requestApi(path, method = 'GET', data, options = {}) {
  const headers = { Authorization: 'Session', ...options.headers };
  if (data) {
    headers['Content-Type'] = 'application/json';
    data = JSON.stringify(data);
  }
  let response;
  try {
    response = await fetch(`/api/${path}`, {
      method, headers, body: data, cache: 'no-store', redirect: 'error', signal: options.signal || session.signal,
    });
  } catch (error) {
    if (error.name === 'AbortError') throw error;
    throw new Error('无法连接服务，请检查网络和服务状态。');
  }
  if (!response.ok) {
    if (response.status === 401 && !$('studio').hidden) location.reload();
    const detail = await response.json().catch(() => null);
    const error = new Error(detail?.error || `请求失败（${response.status}）`);
    error.status = response.status;
    throw error;
  }
  return response;
}

async function api(path, method, data) {
  const response = await requestApi(path, method, data);
  if (response.status === 204) return;
  return response.json();
}

function submit(form, task, error = form.querySelector('.error')) {
  form.onsubmit = async event => {
    event.preventDefault();
    if (form.inert) return;
    form.inert = true;
    form.setAttribute('aria-busy', 'true');
    error.textContent = '';
    try {
      await task();
    } catch (e) {
      error.textContent = e.message;
    } finally {
      form.inert = false;
      form.removeAttribute('aria-busy');
    }
  };
}

function login(token) {
  return requestApi('session', 'POST', null, { headers: { Authorization: `Bearer ${token}` } });
}

async function openStudio() {
  renderTokens(await api('tokens'));
  $('admin').value = '';
  $('gate').hidden = true;
  $('studio').hidden = false;
  $('text').focus();
  refreshHistory();
  clock = setInterval(tick, 1000);
}

submit($('login'), async () => {
  await login($('admin').value.trim());
  await openStudio();
});
$('logout').onclick = async () => {
  try {
    await api('session', 'DELETE');
    dispose();
    location.reload();
  } catch (error) {
    alert(`退出失败：${error.message}`);
  }
};

const loginSettings = $('loginSettings');
$('changeLogin').onclick = () => {
  $('loginStatus').textContent = '';
  loginSettings.showModal();
};
$('randomLogin').onclick = () => {
  const input = $('newLogin');
  input.value = 'admin_' + Array.from(crypto.getRandomValues(new Uint8Array(32)), n => n.toString(16).padStart(2, '0')).join('');
  $('confirmLogin').value = '';
  $('copyStatus').textContent = '已生成，请复制并妥善保存。';
};
$('newLogin').oninput = () => { $('copyStatus').textContent = ''; };
$('copyLogin').onclick = async () => {
  const input = $('newLogin');
  if (!input.value) return input.focus();
  try {
    await navigator.clipboard.writeText(input.value);
    $('copyStatus').textContent = '已复制新 Token。';
  } catch {
    input.type = 'text';
    input.focus();
    input.select();
    $('copyStatus').textContent = '请手动复制选中的新 Token。';
  }
};
$('newLogin').onblur = () => { $('newLogin').type = 'password'; };
loginSettings.onclose = () => {
  $('loginForm').reset();
  $('copyStatus').textContent = '';
  loginSettings.querySelector('.error').textContent = '';
};
submit($('loginForm'), async () => {
  const next = $('newLogin').value;
  if (next !== $('confirmLogin').value) throw new Error('两次输入的新 Token 不一致。');
  await api('admin/token', 'PUT', { current: $('currentLogin').value, new: next });
  loginSettings.close();
  try {
    await login(next);
    $('loginStatus').textContent = '登录 Token 已修改，其他浏览器需重新登录。';
  } catch {
    location.reload();
  }
});

for (const button of document.querySelectorAll('[data-copy]')) {
  button.onclick = async () => {
    const target = $(button.dataset.copy);
    const status = target.closest('.instructions, .snippet, dialog').querySelector('[role=status]');
    try {
      await navigator.clipboard.writeText(target.textContent);
      status.textContent = '已复制';
    } catch {
      const range = document.createRange();
      range.selectNodeContents(target);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      status.textContent = '浏览器不允许自动复制，请手动复制选中的内容。';
    }
  };
}

function showPage(page) {
  for (const tab of document.querySelectorAll('[data-page]')) {
    const current = page === tab.dataset.page;
    $(tab.dataset.page).hidden = !current;
    if (current) tab.setAttribute('aria-current', 'page');
    else tab.removeAttribute('aria-current');
  }
  stopPlayback();
  if (page === 'speech') refreshHistory();
  if (page === 'tokensPage') {
    const language = $('language').value;
    const body = { voice, language, text: languages[language][1] };
    $('curl').textContent = `curl -fsS '${location.origin}/api/voices' -H "Authorization: Bearer $K2_TOKEN"

curl -fsS '${location.origin}/api/tts' \\
  -H "Authorization: Bearer $K2_TOKEN" \\
  -H 'Content-Type: application/json' \\
  -d '${JSON.stringify(body)}' -o speech.wav`;
    document.querySelector('.snippet [role=status]').textContent = '';
  }
  window.scrollTo(0, 0);
}
for (const tab of document.querySelectorAll('[data-page]')) tab.onclick = () => showPage(tab.dataset.page);
for (const cancel of document.querySelectorAll('.cancel')) cancel.onclick = () => cancel.closest('dialog').close();
for (const dialog of document.querySelectorAll('dialog')) {
  dialog.oncancel = event => {
    if (dialog.querySelector('[inert]')) event.preventDefault();
  };
}

function setAudio(player, blob) {
  player.pause();
  if (player.hasAttribute('src')) URL.revokeObjectURL(player.src);
  player.hidden = !blob;
  if (blob) player.src = URL.createObjectURL(blob);
  else {
    player.removeAttribute('src');
    player.load();
  }
}
$('text').oninput = () => { $('counter').textContent = `${$('text').value.length} / 300`; };
$('example').onclick = () => {
  const text = $('text');
  if (text.value && !confirm('用示例替换当前文本？')) return;
  text.value = languages[$('language').value][1];
  text.oninput();
  text.focus();
};

const rows = new Map();
let historyRequest = 0;
 let historyLimit = 30;
 $('more').onclick = () => {
   historyLimit += 30;
   refreshHistory();
 };
let serverOffset = 0;
let clock;

function countdown(seconds) {
  const parts = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
  return parts.map(part => String(part).padStart(2, '0')).join(':');
}

function updateRow(row, position) {
  const playing = row.id === activeId && !player.paused;
  const action = playing ? '暂停' : '播放';
  row.toggle.textContent = action;
  row.toggle.setAttribute('aria-label', `${action}第 ${row.id} 条语音`);
  row.range.value = position;
  row.elapsed.textContent = `${position.toFixed(2)} / ${row.duration.toFixed(2)} 秒`;
  row.range.setAttribute('aria-valuetext', row.elapsed.textContent);
}

function createRow(item) {
  const { id, duration } = item;
  const node = $('historyRow').content.firstElementChild.cloneNode(true);
  const row = {
    id, duration, node, toggle: node.querySelector('.toggle'), range: node.querySelector('input'),
    elapsed: node.querySelector('.elapsed'), expiry: node.querySelector('.expiry'),
  };
  node.querySelector('p').textContent = item.text;
  row.range.max = duration;
  row.range.setAttribute('aria-label', `第 ${id} 条语音播放进度`);
  row.range.oninput = () => {
    const position = row.range.valueAsNumber;
    if (id === activeId) player.currentTime = position;
    updateRow(row, position);
  };
  row.toggle.onclick = () => togglePlayback(row);
  const download = node.querySelector('.download');
  download.setAttribute('aria-label', `下载 WAV，第 ${id} 条语音`);
  download.onclick = () => downloadWav(item);
  updateRow(row, id === activeId ? player.currentTime : 0);
  rows.set(id, row);
  return row;
}

function removeRow(id) {
  if (id === activeId || id === streamId || id === pendingId) stopPlayback();
  rows.get(id)?.node.remove();
  rows.delete(id);
  $('empty').hidden = rows.size !== 0;
}

function tick() {
  const now = performance.now() + serverOffset;
  let expired = false;
  for (const row of rows.values()) {
    const seconds = Math.ceil((row.expires - now) / 1000);
    if (seconds <= 0) {
      removeRow(row.id);
      expired = true;
    } else {
      row.expiry.textContent = `${countdown(seconds)} 后过期`;
    }
  }
  if (expired) refreshHistory();
}

async function refreshHistory() {
  const request = ++historyRequest;
  try {
     const { now, items, more } = await api(`history?limit=${historyLimit}`);
     if (request !== historyRequest) return;
    $('more').hidden = !more || historyLimit >= 5000;
    serverOffset = now / 1000 - performance.now();
    const current = new Set(items.map(item => item.id));
    for (const id of rows.keys()) if (!current.has(id)) removeRow(id);
    const list = $('history');
    items.forEach((item, index) => {
      const row = rows.get(item.id) || createRow(item);
      row.expires = item.expires_at / 1000;
      row.node.querySelector('h3').textContent = `K2-3481 · ${languages[item.language][0]}`;
      const before = list.children[index] || null;
      if (before !== row.node) {
        if (list.moveBefore && row.node.isConnected) list.moveBefore(row.node, before);
        else list.insertBefore(row.node, before);
      }
    });
    $('empty').hidden = items.length !== 0;
    $('historyError').textContent = '';
    tick();
  } catch (error) {
    if (request === historyRequest) $('historyError').textContent = `无法加载最近合成：${error.message}`;
  }
}
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && !$('studio').hidden) refreshHistory();
});

const player = new Audio();
const sources = new Set();
let context;
let playback = 0;
let activeId, pendingId, streamId, replayRequest;

function syncPlayer() {
  const row = rows.get(activeId);
  if (row) updateRow(row, player.currentTime);
  $('stop').hidden = player.paused && !sources.size;
}
player.ontimeupdate = player.onplay = player.onpause = player.onended = syncPlayer;

function stopPlayback() {
  playback++;
  replayRequest?.abort();
  pendingId = streamId = null;
  for (const source of sources) source.stop();
  sources.clear();
  const previous = rows.get(activeId);
  activeId = null;
  setAudio(player, null);
  if (previous) updateRow(previous, 0);
  $('stop').hidden = true;
  return playback;
}
$('stop').onclick = stopPlayback;

async function startPlayer(sequence) {
  try {
    await player.play();
  } catch (error) {
    if (sequence === playback && error.name !== 'AbortError') {
      $('playError').textContent = '无法自动播放，请点击记录中的播放按钮。';
    }
  }
}

function playBlob(id, blob, sequence, position = 0) {
  if (sequence !== playback) return;
  activeId = id;
  setAudio(player, blob);
  player.currentTime = position;
  return startPlayer(sequence);
}

async function fetchWav(id, renew, signal) {
  try {
    const path = `history/${id}/${renew ? 'play' : 'wav'}`;
    const response = await requestApi(path, renew ? 'POST' : 'GET', null, { signal });
    return await response.blob();
  } catch (error) {
    if (error.status === 404) {
      removeRow(id);
      refreshHistory();
    }
    if (error.name !== 'AbortError') $('playError').textContent = error.message;
  }
}

async function replay(id, sequence, renew) {
  replayRequest = new AbortController();
  pendingId = id;
  const blob = await fetchWav(id, renew, replayRequest.signal);
  if (sequence !== playback) return;
  pendingId = null;
  if (!blob) return;
  if (renew) refreshHistory();
  const row = rows.get(id);
  const position = row && row.range.valueAsNumber < row.duration ? row.range.valueAsNumber : 0;
  return playBlob(id, blob, sequence, position);
}

function togglePlayback(row) {
  $('playError').textContent = '';
  if (activeId === row.id && !player.ended) {
    if (player.paused) startPlayer(playback);
    else player.pause();
  } else {
    replay(row.id, stopPlayback(), true);
  }
}

async function downloadWav(item) {
  $('playError').textContent = '';
  const blob = await fetchWav(item.id, false);
  if (!blob) return;
  const link = document.createElement('a');
  link.download = `${item.voice}-${item.language}-${item.id}.wav`;
  link.href = URL.createObjectURL(blob);
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

async function enableStreaming() {
  if (!window.AudioContext || !window.ReadableStream || !('body' in Response.prototype)) return false;
  try {
    context ??= new AudioContext();
    if (context.state === 'suspended') await context.resume();
    return context.state === 'running';
  } catch {
    return false;
  }
}

function schedule(encoded, nextTime) {
  const bytes = Uint8Array.fromBase64 ? Uint8Array.fromBase64(encoded)
    : Uint8Array.from(atob(encoded), char => char.charCodeAt(0));
  const view = new DataView(bytes.buffer);
  const buffer = context.createBuffer(1, bytes.length / 2, 24000);
  const samples = buffer.getChannelData(0);
  for (let i = 0; i < samples.length; i++) samples[i] = view.getInt16(2 * i, true) / 32768;
  const source = context.createBufferSource();
  source.buffer = buffer;
  source.connect(context.destination);
  source.onended = () => {
    sources.delete(source);
    if (!sources.size && player.paused) $('stop').hidden = true;
  };
  const when = Math.max(nextTime, context.currentTime + 0.02);
  source.start(when);
  sources.add(source);
  $('stop').hidden = false;
  return when + buffer.duration;
}

async function readStream(response, sequence) {
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let pending = '';
  let nextTime = 0;
  let id;
  try {
    while (true) {
      const { done, value } = await reader.read();
      pending += decoder.decode(value, { stream: !done });
      const lines = pending.split('\n');
      pending = lines.pop();
      for (const line of lines) {
        const event = JSON.parse(line);
        if (event.error) throw new Error(event.error);
        if (event.pcm && sequence === playback) nextTime = schedule(event.pcm, nextTime);
        if (event.done) id = event.done;
      }
      if (done) break;
    }
    if (!id || pending) throw new Error('合成流中断，请重试。');
  } catch (error) {
    if (sequence === playback) stopPlayback();
    reader.cancel().catch(() => {});
    throw error;
  } finally {
    reader.releaseLock();
  }
  if (sequence !== playback) return;
  if (nextTime) streamId = id;
  else await replay(id, sequence, false);
}

submit($('synthesize'), async () => {
  const text = $('text').value.trim();
  if (!text) throw new Error('请输入要朗读的文本。');
  const data = { voice, text, language: $('language').value };
  const sequence = stopPlayback();
  const label = $('generate').querySelector('span');
  $('playError').textContent = '';
  $('speechStatus').textContent = label.textContent = '正在合成…';
  try {
    const headers = await enableStreaming() ? { Accept: 'application/x-ndjson' } : {};
    const response = await requestApi('speech', 'POST', data, { headers });
    if (response.headers.get('Content-Type').startsWith('audio/wav')) {
      await playBlob(Number(response.headers.get('X-Speech-Id')), await response.blob(), sequence);
    } else {
      await readStream(response, sequence);
    }
    $('speechStatus').textContent = '合成完成';
    refreshHistory();
  } catch (error) {
    $('speechStatus').textContent = '';
    throw error;
  } finally {
    label.textContent = '合成语音';
  }
});

function revokeToken(token) {
  const form = $('actionForm');
  form.querySelector('.error').textContent = '';
  $('actionDetail').textContent = `确认撤销「${token.name}」？使用它的应用将立即失去访问权限。`;
  submit(form, async () => {
    await api(`tokens/${token.id}`, 'DELETE');
    renderTokens(await api('tokens'));
    $('action').close();
  });
  $('action').showModal();
}

function renderTokens(tokens) {
  $('tokens').replaceChildren();
  if (!tokens.length) $('tokens').textContent = '暂无 API Token';
  for (const token of tokens) {
    const row = document.createElement('div');
    row.className = 'row token';
    const name = document.createElement('strong');
    name.textContent = token.name;
    const prefix = document.createElement('code');
    prefix.textContent = `${token.prefix}…`;
    const date = document.createElement('small');
    date.textContent = new Date(typeof token.created_at === 'number' ? token.created_at * 1000 : token.created_at).toLocaleString('zh-CN');
    const revoke = document.createElement('button');
    revoke.className = 'quiet danger';
    revoke.textContent = '撤销';
    revoke.onclick = () => revokeToken(token);
    row.append(name, prefix, date, revoke);
    $('tokens').append(row);
  }
}
submit($('addToken'), async () => {
  const name = $('tokenName').value.trim();
  if (!name) throw new Error('请输入 Token 名称。');
  const created = await api('tokens', 'POST', { name });
  $('tokenName').value = '';
  $('plain').textContent = created.token;
  $('secret').showModal();
  renderTokens(await api('tokens'));
}, $('tokenError'));
$('secret').onclose = () => {
  $('plain').textContent = '';
  $('secret').querySelector('[role=status]').textContent = '';
};

function dispose() {
  if (session.signal.aborted) return;
  historyRequest++;
  clearInterval(clock);
  session.abort();
  stopPlayback();
  context?.close();
}
window.addEventListener('pagehide', dispose);
window.addEventListener('pageshow', event => {
  if (event.persisted) location.reload();
});

openStudio().catch(error => {
  $('gate').hidden = false;
  if (error.status !== 401) $('login').querySelector('.error').textContent = error.message;
  $('admin').focus();
});
