export function parse(text) {
  const items = JSON.parse(text);
  if (!Array.isArray(items) || !items.length || items.length > 250) throw Error('Paste a Magpie cart with 1–250 releases.');
  const seen = new Set();
  return items.map(({url, title, currency, cents, minimum}) => {
    if (typeof url !== 'string' || !/^https:\/\/[a-z0-9-]+\.bandcamp\.com\/(album|track)\/[a-z0-9_-]+$/.test(url)
      || seen.has(url) || typeof title !== 'string') throw Error('Check the release links for invalid or duplicate URLs.');
    seen.add(url);
    const priced = Number.isSafeInteger(minimum) && minimum >= 0 && Number.isSafeInteger(cents)
      && cents >= minimum && cents > 0 && cents <= 99999999
      && typeof currency === 'string' && /^[A-Z]{3}$/.test(currency);
    return {url, title, currency, cents, minimum, priced};
  });
}

// Runs in the extension's isolated world on one exact digital release. Never
// submit forms or click an ambiguous button. Stop if the store UI has changed.
export async function prepare(item) {
  const shown = el => el && el.getClientRects().length && !el.disabled;
  const one = selector => {
    const found = Array.from(document.querySelectorAll(selector)).filter(shown);
    return found.length === 1 ? found[0] : null;
  };
  const wait = async test => {
    for (let i=0; i<50; i++) {
      const result = test();
      if (result) return result;
      await new Promise(resolve => setTimeout(resolve,150));
    }
  };
  const same = () => location.origin + location.pathname === item.url;
  const inCart = () => Array.from(document.querySelectorAll('#sidecartContents a[href]'))
    .some(a => a.href.split(/[?#]/)[0].replace(/\/$/,'') === item.url &&
      !/^(?:x|×|remove)?$/i.test(a.innerText.trim()));
  if (!same() || !item.priced) return 'Review manually';
  if (inCart()) return 'Already in cart';
  const buy = one('.buyItem.digital .main-button button.buy-link');
  const kind = item.url.includes('/track/') ? 'Track' : 'Album';
  if (buy?.innerText.trim() !== 'Buy Digital ' + kind) return 'Review purchase options';
  buy.click();
  const input = await wait(() => one('input#userPrice'));
  const label = input?.closest('.price')?.innerText || '';
  const code = label.match(/\b[A-Z]{3}\b/)?.[0];
  const value = label.match(/\((?:[^\d(]*)(\d+(?:\.\d{1,2})?)\s+or more\)/i);
  const nyp = item.minimum === 0 && /name your price/i.test(buy.closest('.main-button')?.innerText || '');
  if (code !== item.currency || !(nyp || (value && Math.round(Number(value[1])*100) === item.minimum)))
    return 'Price changed or unavailable';
  input.value = (item.cents/100).toFixed(2);
  for (const event of ['input','change','keyup','blur']) input.dispatchEvent(new Event(event,{bubbles:true}));
  const add = await wait(() => one('.cart-button-wrapper button'));
  if (!same() || !shown(input) || Math.round(Number(input.value)*100) !== item.cents ||
      add?.innerText.trim() !== 'Add to cart' || inCart() ||
      one('input#notify-me:checked') || one('input#notify-me-label:checked')) return 'Review manually';
  add.click();
  return await wait(inCart) ? 'Added' : 'Check cart before retrying';
}

// Injected on a new page that has never clicked Add. Return only approved
// links and distinguish an unreadable sidebar from a missing release.
export function readCart(urls) {
  const found = new Set();
  let readable = false;
  for (const link of document.querySelectorAll('#sidecartContents a[href]')) {
    if (/^(?:x|×|remove)?$/i.test(link.innerText.trim())) continue;
    const url = link.href.split(/[?#]/)[0].replace(/\/$/,'');
    if (!/^https:\/\/[a-z0-9-]+\.bandcamp\.com\/(album|track)\/[a-z0-9_-]+$/.test(url)) continue;
    readable = true;
    if (urls.includes(url)) found.add(url);
  }
  return readable ? [...found] : null;
}

// Use the original checked set throughout. Retry only releases independently
// observed missing, once each, then verify the entire set again.
export async function fillCart(items, {add, inspect, guard, progress, mark}) {
  const selected = items.filter(item => item.priced);
  const urls = selected.map(item => item.url);
  if (!urls.length) throw Error('Select at least one priced release.');
  async function send(item, retry) {
    await guard();
    mark(item, retry ? 'Retrying missing release…' : 'Checking release…');
    const result = await add(item);
    if (!['Added', 'Already in cart', 'Check cart before retrying'].includes(result)) {
      mark(item, result || 'Check release manually');
      throw Error('Paused. Check the release page before continuing.');
    }
    mark(item, 'Awaiting cart verification');
  }
  async function check() {
    await guard();
    progress('Verifying the full cart on a fresh Bandcamp page…');
    const found = await inspect(urls);
    await guard();
    if (!Array.isArray(found)) throw Error('Could not read the fresh cart. Check Bandcamp manually.');
    const present = new Set(found);
    const missing = selected.filter(item => !present.has(item.url));
    for (const item of selected) {
      mark(item, present.has(item.url) ? 'Verified in cart' : 'Missing from cart');
    }
    return missing;
  }
  for (const [i, item] of selected.entries()) {
    progress('Checking release '+(i+1)+' of '+selected.length+'…');
    await send(item, false);
  }
  let missing = await check();
  const retried = missing.length;
  if (retried) {
    for (const [i,item] of missing.entries()) {
      progress('Retrying missing release '+(i+1)+' of '+retried+'…');
      await send(item, true);
    }
    missing = await check();
  }
  return {missing, retried, verified: selected.length - missing.length};
}


// Auto-refresh may only remove rows. Require a fresh human review for any
// new URL or price, even if another release disappeared at the same time.
export function removedPages(previous, next) {
  try {
    const old = new Map(parse(previous).map(item => [item.url, JSON.stringify(item)]));
    for (const item of next === '[]' ? [] : parse(next)) {
      if (old.get(item.url) !== JSON.stringify(item)) return null;
      old.delete(item.url);
    }
    return new Set(old.keys());
  } catch { return null; }
}
