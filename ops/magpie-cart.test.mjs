import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parse, prepare, readCart, fillCart } from './magpie-cart/cart.mjs';

const offer = {url:'https://artist.bandcamp.com/album/example', title:'Example', currency:'USD', minimum:0, cents:100};
const [item] = parse(JSON.stringify([offer]));

test('only valid, unique Bandcamp releases with approved prices can be added', () => {
  assert.throws(() => parse(JSON.stringify([offer, offer])));
  assert.throws(() => parse(JSON.stringify([{...offer,url:'https://artist.bandcamp.com.evil.test/album/example'}])));
  for (const changes of [{cents:0}, {minimum:200}, {currency:null}]) {
    assert.equal(parse(JSON.stringify([{...offer,...changes}]))[0].priced, false);
  }
});

test('remove links do not count as cart entries, and reruns skip existing albums', async () => {
  const link = innerText => ({href:item.url, innerText});
  const links = [link('×'), link('x')];
  const clicks = [];
  const visible = {getClientRects: () => [{}]};
  const buy = {...visible, innerText:'Buy Digital Album', closest:()=>({innerText:'Name your price'}), click:()=>clicks.push('buy')};
  const input = {...visible, closest:()=>({innerText:'USD'}), dispatchEvent(){}};
  const add = {...visible, innerText:'Add to cart', click:()=>{clicks.push('add'); links.push(link('Example'));}};
  const controls = {
    '#sidecartContents a[href]':links,
    '.buyItem.digital .main-button button.buy-link':[buy],
    'input#userPrice':[input],
    '.cart-button-wrapper button':[add],
  };
  globalThis.location = new URL(item.url);
  globalThis.document = {querySelectorAll: selector => controls[selector] || []};
  try {
    assert.equal(await prepare({...item, currency:'GBP'}), 'Price changed or unavailable');
    assert.deepEqual(clicks, ['buy']);
    assert.equal(await prepare(item), 'Added');
    assert.equal(input.value, '1.00');
    assert.equal(await prepare(item), 'Already in cart');
    assert.deepEqual(clicks, ['buy','buy','add']);
  } finally {
    delete globalThis.document;
    delete globalThis.location;
  }
});

const releases = Array.from({length:14}, (_,i) => ({
  ...item, url: item.url + '-' + i, title: 'Release '+i
}));
const lost = releases[10];

test('fresh sidebar checks exact release links, ignores removal links and unrelated items', () => {
  const links = [
    {href:lost.url,innerText:'×'}, {href:lost.url,innerText:'x'},
    {href:item.url+'?from=fan',innerText:'Example, digital album'},
    {href:item.url,innerText:'Example'}, {href:item.url+'-extra',innerText:'Other album'},
  ];
  globalThis.document={querySelectorAll: sel => sel==='#sidecartContents a[href]' ? links : []};
  try {
    assert.deepEqual(readCart([item.url,lost.url]),[item.url]);
    links.length=0;
    assert.equal(readCart([item.url]),null);
  } finally { delete globalThis.document; }
});

function simulate() {
  const saved = new Set(), attempts = [], snapshots = [], labels = new Map();
  return {
    attempts, snapshots, saved, labels,
    async guard(){}, progress(){},
    mark(i,text){labels.set(i.url,text)},
    async add(i) {
      attempts.push(i.url);
      if (saved.has(i.url)) return 'Already in cart';
      if (i!==lost || snapshots.length) saved.add(i.url);
      return 'Added';
    },
    async inspect(urls) {
      snapshots.push(urls.filter(url=>saved.has(url)));
      return snapshots.at(-1);
    },
  };
}

test('14 provisional adds with one lost save recheck as 13, retry one, then verify all 14',async () => {
  const s=simulate();
  const result=await fillCart([...releases,{...item,priced:false}],s);
  assert.deepEqual(s.snapshots.map(a=>a.length),[13,14]);
  assert.deepEqual(s.attempts,[...releases.map(i=>i.url),lost.url]);
  assert.deepEqual(result,{missing:[],retried:1,verified:14});
  assert.equal(s.labels.get(lost.url),'Verified in cart');
});

test('permanent miss is reported, and the second pass catches other newly missing releases',async () => {
  const s=simulate();
  s.add=async i=>{
    s.attempts.push(i.url);
    if (i!==lost) s.saved.add(i.url);
    if (s.snapshots.length) s.saved.delete(releases[0].url);
    return 'Added';
  };
  const result=await fillCart(releases,s);
  assert.equal(s.attempts.length,15);
  assert.deepEqual(result,{missing:[releases[0],lost],retried:1,verified:12});
  assert.equal(s.labels.get(lost.url),'Missing from cart');
});

test('no retries when complete, when prices change, when stopped or when the cart cannot be read',async () => {
  const s=simulate();
  s.saved.add(item.url);
  assert.equal((await fillCart([item],s)).retried,0);
  assert.equal(s.snapshots.length,1);
  const unreadable=simulate();
  unreadable.inspect=async()=>null;
  await assert.rejects(fillCart([lost],unreadable),/Could not read/);
  assert.equal(unreadable.attempts.length,1);
  const changed=simulate();
  changed.add=async()=> 'Price changed or unavailable';
  await assert.rejects(fillCart([item],changed),/Paused/);
  assert.equal(changed.snapshots.length,0);
  const stopped=simulate();
  stopped.guard=async()=>{if(stopped.snapshots.length) throw Error('Stopped')};
  await assert.rejects(fillCart(releases,stopped),/Stopped/);
  assert.equal(stopped.attempts.length,14);
});

test('inventory updates remove only resolved pages and never auto-approve changes', async () => {
  const {removedPages} = await import('./magpie-cart/cart.mjs');
  const old = JSON.stringify(releases);
  assert.deepEqual([...removedPages(old, JSON.stringify(releases.slice(1)))], [releases[0].url]);
  assert.equal(removedPages(old,'[]').size,14);
  assert.equal(removedPages(old, JSON.stringify([{...releases[0], cents:700}])), null);
  assert.equal(removedPages(old, JSON.stringify([offer])), null);
  assert.equal(removedPages(old, 'bad data'), null);
});
