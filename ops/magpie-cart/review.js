import {parse, prepare, readCart, fillCart, removedPages} from './cart.mjs';
const $ = id => document.getElementById(id);
let entries = [], stopping = false, local = null;
async function readPlan() {
  const response = await fetch(chrome.runtime.getURL('batch.json'), {cache:'no-store'});
  if (!response.ok) throw Error('No cart yet');
  return response.text();
}
function clear() {
  entries = [];
  $('items').replaceChildren();
  $('status').textContent = '';
  $('run').hidden = true;
  $('run').disabled = false;
}
$('plan').oninput = () => { local = null; clear(); };
$('review').onclick = () => {
  clear();
  local = null;
  try {
    for (const item of parse($('plan').value)) {
      const row = document.createElement('label');
      const box = document.createElement('input');
      box.type = 'checkbox';
      box.checked = item.priced;
      box.disabled = !item.priced;
      const info = document.createElement('span');
      const link = document.createElement('a');
      link.href = item.url;
      link.target = '_blank';
      link.rel = 'noopener noreferrer';
      link.textContent = item.title;
      const note = document.createElement('small');
      note.textContent = item.url;
      info.append(link,note);
      const price = document.createElement('strong');
      price.textContent = item.priced ? item.currency+' '+(item.cents/100).toFixed(2) : 'Open manually';
      row.append(box,info,price);
      $('items').append(row);
      entries.push({item,box,note,row});
    }
    $('run').hidden = !entries.some(e => e.item.priced);
  } catch (e) { $('status').textContent = e.message; }
};
$('load').onclick = async () => {
  clear();
  if (local !== null) $('plan').value = '';
  local = null;
  $('load').disabled = true;
  try {
    const text = await readPlan();
    if (text === '[]') {
      $('status').textContent = 'No approved releases. In Magpie press B, then b for Bandcamp and y to approve. Refresh here.';
      return;
    }
    $('plan').value = text;
    $('review').click();
    local = text;
    if (entries.length) $('status').textContent = entries.length+' approved pages · '+entries.filter(e => e.item.priced).length+' eligible for cart';
  } catch {
    $('status').textContent = 'In Magpie press B, then b for Bandcamp and y to approve. Refresh here.';
  } finally { $('load').disabled = false; }
};
$('load').click();

// Keep an open review tab in sync with Magpie's inventory without touching
// pasted lists, checked choices, an active cart run or the website cart.
async function refreshDownloads() {
  const previous = local;
  if (previous === null || document.hidden || $('load').disabled) return;
  const text = await readPlan().catch(() => null);
  if (text === null || text === previous || previous !== local || $('load').disabled) return;
  const removed = removedPages(previous, text);
  if (!removed) {
    $('status').textContent = 'Approvals changed. Refresh from Magpie to review.';
    $('run').disabled = true;
    return;
  }
  entries = entries.filter(({item,row}) => {
    if (!removed.has(item.url)) return true;
    row.remove();
    return false;
  });
  $('run').hidden = !entries.some(e => e.item.priced);
  local = $('plan').value = text;
  $('status').textContent = entries.length ? entries.length+' outstanding releases' : 'No outstanding releases in Magpie.';
}
window.addEventListener('focus', refreshDownloads);
setInterval(refreshDownloads, 5000);
$('stop').onclick = () => { stopping = true; };
const delay = ms => new Promise(resolve => setTimeout(resolve,ms));

async function guard() {
  if (stopping) throw Error('Stopped. Check your Bandcamp cart before continuing.');
  if (local !== null && await readPlan().catch(() => null) !== local) {
    throw Error('Selections changed. Refresh from Magpie.');
  }
}

async function openPage(url) {
  const tab = await chrome.tabs.create({url, active:false});
  for (let i=0;i<80;i++) {
    await delay(250);
    const t = await chrome.tabs.get(tab.id);
    if (t.status === 'complete' && t.url === url) return tab.id;
  }
  throw Error('Bandcamp page did not finish loading. Check the open tab.');
}

async function closeBackgroundTab(id, url) {
  const tab = await chrome.tabs.get(id).catch(() => null);
  if (tab && !tab.active && tab.url === url) await chrome.tabs.remove(id).catch(() => {});
}

async function add(item) {
  const id = await openPage(item.url);
  await guard();
  const [reply] = await chrome.scripting.executeScript({target:{tabId:id},func:prepare,args:[item]});
  // A visible cart row can precede Bandcamp's save. Give the page time to
  // finish, then rely on the separate read-only check for confirmation.
  if (reply.result === 'Added') await delay(1200);
  if (['Added','Already in cart','Check cart before retrying'].includes(reply.result)) {
    await closeBackgroundTab(id,item.url);
  }
  return reply.result;
}

async function inspect(urls) {
  // Never inspect a tab in which we clicked Add, even for a one-item batch.
  const url = urls[0] + '?magpie_verify=' + Date.now();
  const id = await openPage(url);
  try {
    for (let attempt=0;attempt<3;attempt++) {
      await delay(600);
      await guard();
      if ((await chrome.tabs.get(id)).url !== url) break;
      const [reply] = await chrome.scripting.executeScript({target:{tabId:id},func:readCart,args:[urls]});
      if (Array.isArray(reply.result) && (reply.result.length === urls.length || attempt === 2)) {
        return reply.result;
      }
    }
    return null;
  } finally {
    await closeBackgroundTab(id,url);
  }
}

$('run').onclick = async () => {
  const selected = entries.filter(e => e.item.priced && e.box.checked);
  const progress = text => { $('status').textContent = text; };
  if (!selected.length) return progress('Check at least one release first.');
  const notes = new Map(selected.map(e => [e.item.url,e.note]));
  const mark = (item,text) => { notes.get(item.url).textContent = text; };
  stopping = false;
  $('load').disabled = $('plan').disabled = $('review').disabled = $('run').disabled = true;
  $('stop').hidden = false;
  for (const e of entries) {
    e.box.disabled = true;
    if (e.item.priced) e.note.textContent = e.box.checked ? 'Queued' : 'Skipped';
  }
  try {
    const {missing, retried, verified} = await fillCart(selected.map(e=>e.item), {
      add, inspect, guard, progress, mark
    });
    let text = 'Verified ' + verified + ' of ' + selected.length + ' selected releases in cart. ';
    if (retried) text += 'Retried ' + retried + '. ';
    if (missing.length) text += 'Still missing after retry — ' + missing.map(i=>i.title).join(', ') + '. ';
    progress(text + 'No payment submitted. ');
  } catch (err) {
    progress((err instanceof Error ? err.message : 'Check the open Bandcamp page.') + ' Cart verification incomplete. ');
  } finally {
    for (const {item,box,note} of entries) {
      box.disabled = !item.priced;
      if (['Queued','Checking release…','Retrying missing release…','Awaiting cart verification'].includes(note.textContent)) {
        note.textContent = 'Unverified · check Bandcamp';
      }
    }
    $('stop').hidden = true;
    $('load').disabled = $('plan').disabled = $('review').disabled = $('run').disabled = false;
    const link = document.createElement('a');
    link.href = selected[0].item.url;
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
    link.textContent = 'View cart on Bandcamp';
    $('status').append(link);
  }
};
