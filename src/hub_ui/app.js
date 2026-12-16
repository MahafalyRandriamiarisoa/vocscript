'use strict';
// Publié sous un préfixe (« /vocscript-hub ») : sans barre finale, les chemins relatifs partiraient ailleurs.
if (!location.pathname.endsWith('/')) location.replace(location.pathname + '/' + location.search + location.hash);
// Hub vocscript : aucune dépendance, aucun appel hors de 127.0.0.1. Tout le texte venant des
// transcripts passe par textContent (jamais innerHTML).

const KINDS = { dictee: 'Dictée', ecoute: 'Écoute passive', reunion: 'Réunion', telephone: 'Téléphone', fichier: 'Fichier' };
const main = document.getElementById('main');
// hauteur de l'en-tête collant, sous lequel se cale la barre de lecture (variable CSS --hh)
const fitHeader = () => document.documentElement.style.setProperty('--hh', (document.querySelector('.topbar')?.offsetHeight || 0) + 'px');
let days = Number(sessionStorage.getItem('days') ?? 30);
let META = { replica: false, llm: false };
let seq = 0; // rendu en cours : une réponse tardive d'un onglet quitté est ignorée

// Icônes vectorielles (tracés fixes, aucune donnée de l'utilisateur).
const ICONS = {
  pencil: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M11.2 2.6l2.2 2.2-7.6 7.6-2.9.7.7-2.9z"/></svg>',
  close: '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" aria-hidden="true"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7"/></svg>',
};
function icon(name) {
  const e = document.createElement('span');
  e.className = 'ic';
  e.innerHTML = ICONS[name] || '';
  return e;
}
function h(tag, props, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'style') e.style.cssText = v;
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v === true ? '' : v);
  }
  for (const k of kids.flat(Infinity)) if (k != null && k !== false) e.append(k.nodeType ? k : document.createTextNode(String(k)));
  return e;
}
function svg(tag, attrs, ...kids) {
  const e = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
  for (const k of kids.flat(Infinity)) if (k != null) e.append(k.nodeType ? k : document.createTextNode(String(k)));
  return e;
}
// Remplace le contenu d'un élément ; tableaux aplatis, null et false ignorés.
function set(el, ...kids) {
  el.replaceChildren(...kids.flat(Infinity).filter(k => k != null && k !== false).map(k => k.nodeType ? k : document.createTextNode(String(k))));
}
async function api(path, body) {
  const r = await fetch(path, body === undefined ? {} : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (r.status === 401) { location.reload(); throw new Error('connexion requise'); }
  if (!r.ok) throw new Error(j.error || `erreur ${r.status}`);
  return j;
}
const nf = new Intl.NumberFormat('fr-FR');
const n0 = x => nf.format(Math.round(x));
function dur(min) {
  if (min < 1) return [Math.round(min * 60), 's'];
  if (min < 90) return [Math.round(min), 'min'];
  return [(min / 60).toFixed(1).replace('.', ','), 'h'];
}
const durS = s => dur(s / 60).join(' ');
const dayLabel = d => new Date(d + 'T12:00:00').toLocaleDateString('fr-FR', { weekday: 'long', day: 'numeric', month: 'long' });
const shortDay = d => new Date(d + 'T12:00:00').toLocaleDateString('fr-FR', { day: 'numeric', month: 'short' });
const tag = k => h('span', { class: `tag k-${k}` }, KINDS[k] || k);
const debounce = (f, ms = 220) => { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => f(...a), ms); }; };
const loading = () => h('div', { class: 'empty' }, 'Chargement…');
const failed = e => h('div', { class: 'note warn' }, String(e.message || e));

// --- graphiques ------------------------------------------------------------------

// Barres empilées par jour. series : [{ key, label, cls, get(day) }]
function stacked(data, series, unit) {
  const W = 640, H = 190, L = 34, B = 20, T = 8;
  const totals = data.map(d => series.reduce((s, x) => s + x.get(d), 0));
  // maximum arrondi à un pair : graduations entières et distinctes (0, 1, 2 et non 0, 1, 1)
  const max = Math.max(2, Math.ceil(Math.max(...totals) / 2) * 2);
  const step = (W - L) / data.length, bw = Math.max(1, Math.min(26, step * 0.72));
  const y = v => T + (H - T - B) * (1 - v / max);
  const g = svg('svg', { class: 'chart', viewBox: `0 0 ${W} ${H}`, role: 'img' });
  for (const f of [0, 0.5, 1]) {
    g.append(svg('line', { class: 'axis', x1: L, x2: W, y1: y(max * f), y2: y(max * f) }),
      svg('text', { x: L - 5, y: y(max * f) + 3, 'text-anchor': 'end' }, n0(max * f)));
  }
  const every = Math.ceil(data.length / 8);
  data.forEach((d, i) => {
    const x = L + i * step + (step - bw) / 2;
    let acc = 0;
    for (const s of series) {
      const v = s.get(d);
      if (!v) continue;
      const r = svg('rect', { class: 'bar', x, width: bw, y: y(acc + v), height: Math.max(0.5, y(acc) - y(acc + v)), rx: 1.5, style: `fill: var(--k-${s.key})` });
      r.append(svg('title', {}, `${shortDay(d.day)} · ${s.label} : ${n0(v)} ${unit}`));
      g.append(r);
      acc += v;
    }
    if (i % every === 0) g.append(svg('text', { x: x + bw / 2, y: H - 6, 'text-anchor': 'middle' }, shortDay(d.day)));
  });
  return h('div', {}, g, h('div', { class: 'legend' }, series.map(s => h('span', { class: `k-${s.key}` }, s.label))));
}

function heatmap(heat) {
  const max = Math.max(1, ...heat.flat());
  const box = h('div', { class: 'heat' }, h('span'));
  for (let i = 0; i < 24; i++) box.append(h('span', { class: 'hh' }, i % 3 === 0 ? i : ''));
  ['lun', 'mar', 'mer', 'jeu', 'ven', 'sam', 'dim'].forEach((d, r) => {
    box.append(h('span', {}, d));
    heat[r].forEach((v, c) => box.append(h('div', {
      class: 'cell', title: `${d} ${c} h : ${n0(v)} mots`,
      style: v ? `background: color-mix(in srgb, var(--accent) ${Math.round(18 + 82 * Math.sqrt(v / max))}%, var(--soft))` : '',
    })));
  });
  return box;
}

function bars(rows, { name, value, num, href, cls }) {
  const max = Math.max(1, ...rows.map(value));
  return h('div', { class: 'bars' }, rows.map(r => [
    href ? h('a', { class: 'name', href: href(r), title: 'Voir les occurrences' }, name(r)) : h('span', { class: 'name', title: name(r) }, name(r)),
    h('div', { class: 'track' }, h('div', { class: `fill ${cls || ''}`, style: `width:${(100 * value(r) / max).toFixed(1)}%` })),
    h('span', { class: 'num' }, num ? num(r) : n0(value(r))),
  ]));
}

function kpi(label, value, unit, hint) {
  return h('div', { class: 'card kpi' }, h('div', { class: 'label' }, label),
    h('div', { class: 'value' }, value, unit && h('i', {}, unit)), hint && h('div', { class: 'hint' }, hint));
}

// --- vue d'ensemble ------------------------------------------------------------------

async function viewOverview(my) {
  const o = await api(`api/overview?days=${days}`);
  if (my !== seq) return;
  const t = o.totals, k = t.kinds;
  const listen = k.ecoute || { n: 0, minutes: 0, words: 0 };
  const rec = ['reunion', 'telephone', 'fichier'].map(x => k[x] || { n: 0, minutes: 0, words: 0 });
  const recMin = rec.reduce((s, x) => s + x.minutes, 0), recN = rec.reduce((s, x) => s + x.n, 0);
  const allWords = t.dict_words + Object.values(k).reduce((s, x) => s + x.words, 0);
  const active = o.days.filter(d => d.words > 0).length;
  const words = h('div');
  const showWords = which => {
    set(words, 
      h('div', { class: 'seg' }, [['tout', 'Tout'], ['dictee', 'Dictée'], ['ecoute', 'Écoute passive']].map(([key, lab]) =>
        h('button', { class: key === which ? 'on' : '', onclick: () => showWords(key) }, lab))),
      o.top_words[which].length
        ? bars(o.top_words[which].slice(0, 24), { name: r => r.w, value: r => r.n, href: r => `#mots/${encodeURIComponent(r.w)}` })
        : h('div', { class: 'empty' }, 'Rien sur la période'));
  };
  showWords('tout');
  set(main,
    h('h1', {}, 'Vue d\'ensemble'),
    allWords === 0 && META.app && h('div', { class: 'banner' }, h('div', { class: 'grow' },
      h('b', {}, 'Rien encore sur la période. '), 'Maintenez ', h('kbd', { class: 'k' }, 'Fn'), ' et parlez pour dicter dans n\'importe quelle app, ou ',
      h('kbd', { class: 'k' }, 'Fn'), ' + ', h('kbd', { class: 'k' }, 'Espace'), ' pour enregistrer une réunion.')),
    h('p', { class: 'sub' }, days ? `${days} derniers jours` : 'Depuis le début', ` · ${active} jour${active > 1 ? 's' : ''} avec de la voix`),
    h('div', { class: 'grid kpis' },
      kpi('Mots captés', n0(allWords), null, 'dictée + transcripts'),
      kpi('Dictées', n0(t.dictations), null, `${n0(t.dict_words)} mots · ${n0(t.wpm)} mots/min`),
      kpi('Temps gagné', ...dur(t.saved_minutes), 'vs clavier à 40 mots/min'),
      kpi('Écoute passive', ...dur(listen.minutes), `${listen.n} conversation${listen.n > 1 ? 's' : ''} · ${n0(listen.words)} mots`),
      kpi('Enregistrements', ...dur(recMin), `${recN} réunion(s), appels, fichiers`),
      kpi('Latence dictée', n0(t.latency_p50_ms), 'ms', `p95 ${n0(t.latency_p95_ms)} ms`)),
    h('div', { class: 'grid two' },
      h('div', { class: 'card' }, h('h2', {}, 'Minutes de parole transcrites par jour'),
        stacked(o.days, ['ecoute', 'reunion', 'telephone', 'fichier'].map(key => ({ key, label: KINDS[key], get: d => d.minutes[key] || 0 })), 'min')),
      h('div', { class: 'card' }, h('h2', {}, 'Mots dictés par jour'),
        stacked(o.days, [{ key: 'dictee', label: 'Dictée (Fn)', get: d => d.dict_words }], 'mots'))),
    h('div', { class: 'grid three' },
      h('div', { class: 'card' }, h('h2', {}, 'Quand je parle'), heatmap(o.heat),
        h('p', { class: 'muted small' }, 'Mots par jour de la semaine et par heure, toutes sources confondues.')),
      h('div', { class: 'card' }, h('h2', {}, 'Où je dicte'),
        o.apps.length ? bars(o.apps, { name: r => r.app, value: r => r.words, num: r => `${n0(r.words)} mots · ${r.n}`, cls: 'k-dictee' })
          : h('div', { class: 'empty' }, 'Aucune dictée sur la période')),
      h('div', { class: 'card' }, h('h2', {}, 'Mots les plus fréquents'), words,
        h('p', { class: 'muted small' }, 'Hors mots vides. Cliquez un mot pour voir comment il a été transcrit.'))));
}

// --- écoute passive ------------------------------------------------------------------

// Markdown minimal des comptes rendus (titres, puces, gras), construit en nœuds : jamais d'innerHTML.
function inline(t) {
  return t.split(/(\*\*[^*]+\*\*)/).map(p => /^\*\*[^*]+\*\*$/.test(p) ? h('b', {}, p.slice(2, -2)) : p.replace(/`/g, ''));
}
function md(text) {
  const out = h('div', { class: 'md' });
  let list = null;
  for (const raw of text.split('\n')) {
    const l = raw.trim();
    if (!l || /^-{3,}$/.test(l)) { list = null; continue; }
    const head = l.match(/^(#{1,4})\s+(.*)$/), item = l.match(/^(?:[-*•]|\d+[.)])\s+(.*)$/);
    if (head) { list = null; out.append(h(head[1].length <= 1 ? 'h3' : 'h4', {}, inline(head[2]))); }
    else if (item) { if (!list) { list = h('ul'); out.append(list); } list.append(h('li', {}, inline(item[1]))); }
    else { list = null; out.append(h('p', {}, inline(l))); }
  }
  return out;
}

function summaryBlock(s, cls) {
  if (!s) return null;
  if (s.kind === 'llm') return h('div', { class: cls || 'llm' }, md(s.text));
  return s.lines.length ? h('ul', {}, s.lines.map(l => h('li', {}, l))) : h('div', { class: 'muted small' }, 'Trop court pour en tirer des extraits.');
}

async function viewPassive(my) {
  const [p, o] = await Promise.all([api(`api/passive?days=${days}`), api(`api/overview?days=${days}`)]);
  if (my !== seq) return;
  const tot = p.days.reduce((a, d) => ({ n: a.n + d.n, min: a.min + d.minutes, words: a.words + d.words }), { n: 0, min: 0, words: 0 });
  const anyLlm = p.days.some(d => d.items.some(i => i.summary.kind === 'llm'));
  set(main, 
    h('h1', {}, 'Écoute passive'),
    h('p', { class: 'sub' }, 'Ce que le micro a capté en continu, conversation par conversation.'),
    h('div', { class: 'grid kpis' },
      kpi('Parole captée', ...dur(tot.min), `${p.days.length} jour${p.days.length > 1 ? 's' : ''}`),
      kpi('Conversations', n0(tot.n), null, tot.n ? `${durS(60 * tot.min / tot.n)} en moyenne` : ''),
      kpi('Mots', n0(tot.words), null, tot.min ? `${n0(tot.words / tot.min)} mots/min` : ''),
      kpi('Par jour d\'écoute', ...dur(p.days.length ? tot.min / p.days.length : 0), 'de parole transcrite')),
    !anyLlm && h('div', { class: 'note' }, o.llm
      ? 'Les résumés ci-dessous sont des extraits automatiques. Ouvrez une conversation pour demander un vrai compte rendu au LLM.'
      : 'Sans LLM activé, les résumés sont des extraits automatiques : les phrases qui portent les sujets récurrents de chaque conversation. Activez [llm] dans la configuration pour de vrais comptes rendus.'),
    p.days.length ? p.days.map(d => h('div', { class: 'card day' },
      h('div', { class: 'day-head' }, h('h2', {}, dayLabel(d.day)),
        h('span', { class: 'muted' }, `${dur(d.minutes).join(' ')} · ${d.n} conversation${d.n > 1 ? 's' : ''} · ${n0(d.words)} mots`)),
      h('div', { class: 'chips' }, d.keywords.map(w => h('a', { class: 'chip', href: `#mots/${encodeURIComponent(w)}` }, w))),
      h('div', { class: 'tl' }, d.items.map(i => h('i', {
        title: `${i.start} · ${durS(i.duration_s)} · ${i.title}`,
        style: `left:${(100 * i.start_min / 1440).toFixed(2)}%;width:${(100 * i.duration_s / 86400).toFixed(2)}%`,
      }))),
      h('div', { class: 'tl-axis' }, ['0 h', '6 h', '12 h', '18 h', '24 h'].map(x => h('span', {}, x))),
      d.items.map(i => h('div', { class: 'conv' },
        h('div', { class: 'h' }, i.start, h('small', {}, durS(i.duration_s))),
        h('div', {}, h('a', { class: 't', href: `#transcripts/${i.id}` }, i.title || '(sans sujet)'),
          h('span', { class: 'muted small' }, ` · ${n0(i.words)} mots`),
          summaryBlock(i.summary, 'llm clamp')))))) : h('div', { class: 'empty' }, 'Aucune écoute continue sur la période. Elle s\'active depuis le menu vocscript de la barre des menus, entrée « Écoute continue ».'));
}

// --- transcripts ------------------------------------------------------------------

const tstate = { q: '', kind: 'tout' };

function marked(snippet) {
  // l'index plein texte encadre les mots trouvés par [ ]
  return snippet.split(/(\[[^\]]+\])/).map(p => /^\[.+\]$/.test(p) ? h('mark', {}, p.slice(1, -1)) : p);
}
const clock = s => { const m = Math.floor(s / 60); return `${String(Math.floor(m / 60)).padStart(2, '0')}:${String(m % 60).padStart(2, '0')}:${String(Math.floor(s % 60)).padStart(2, '0')}`.replace(/^00:/, ''); };

async function viewTranscripts(my, id) {
  const list = h('div', { class: 'list' }), detail = h('div', { class: 'card detail' });
  const search = h('input', { type: 'search', placeholder: 'Rechercher dans tous les transcripts…', value: tstate.q });
  const kinds = h('div', { class: 'seg', style: 'margin:10px 0 0' });
  const load = async () => {
    set(kinds, ...['tout', 'ecoute', 'reunion', 'telephone', 'fichier'].map(k =>
      h('button', { class: k === tstate.kind ? 'on' : '', onclick: () => { tstate.kind = k; load(); } }, k === 'tout' ? 'Tout' : KINDS[k])));
    let r;
    try { r = await api(`api/transcripts?kind=${tstate.kind}&q=${encodeURIComponent(tstate.q)}`); } catch (e) { set(list, failed(e)); return; }
    if (my !== seq) return;
    set(list, ...(r.transcripts.length ? r.transcripts.map(t =>
      h('a', { class: 'item' + (t.id === id ? ' on' : ''), href: `#transcripts/${t.id}`, 'data-id': t.id },
        h('div', { class: 't' }, t.title || '(sans sujet)'),
        h('div', { class: 'm' }, tag(t.kind), h('span', {}, t.date), h('span', {}, durS(t.duration_s)), h('span', {}, `${n0(t.words)} mots`)),
        h('div', { class: 's' }, marked(t.snippet)))) : [h('div', { class: 'empty' }, 'Aucun transcript')]));
  };
  search.addEventListener('input', debounce(() => { tstate.q = search.value.trim(); load(); }));
  set(main, h('h1', {}, 'Transcripts'), h('p', { class: 'sub' }, 'Réunions, appels, fichiers et écoute passive.'),
    h('div', { class: 'split' }, h('div', { class: 'card' }, search, kinds, list), detail));
  await load();
  if (!id) { set(detail, h('div', { class: 'empty' }, 'Choisissez un transcript dans la liste.')); return; }
  set(detail, loading());
  let t;
  try { t = await api(`api/transcripts/${id}`); } catch (e) { set(detail, failed(e)); return; }
  if (my !== seq) return;
  const sum = h('div', { class: 'summary' });
  const drawSum = s => set(sum, h('div', { class: 'k' }, s.kind === 'llm' ? 'Compte rendu' : 'Extraits automatiques (sans LLM)'), summaryBlock(s));
  drawSum(t.summary);
  const ask = h('button', { class: 'btn', onclick: async () => {
    ask.disabled = true; ask.textContent = 'Compte rendu en cours…';
    try { drawSum((await api(`api/transcripts/${id}/summary`, {})).summary); ask.remove(); }
    catch (e) { ask.disabled = false; ask.textContent = 'Compte rendu par le LLM'; sum.append(failed(e)); }
  } }, 'Compte rendu par le LLM');
  set(detail, 
    h('h1', {}, t.title || '(sans sujet)'),
    h('div', { class: 'row wrap muted' }, tag(t.kind), h('span', {}, t.date), h('span', {}, durS(t.duration_s)), h('span', {}, `${n0(t.words)} mots`), h('span', {}, t.model)),
    h('div', { class: 'chips', style: 'margin-top:10px' }, t.keywords.map(w => h('a', { class: 'chip', href: `#mots/${encodeURIComponent(w)}` }, w))),
    sum,
    h('div', { class: 'row wrap' }, t.media && !META.replica && h('button', { class: 'btn primary', onclick: () => { location.hash = `lecture/${id}`; } }, 'Écouter et corriger les voix'),
      t.summary.kind !== 'llm' && META.llm && ask,
      t.depot && h('button', { class: 'btn', onclick: () => api(`api/transcripts/${id}/reveal`, {}).catch(() => {}) }, 'Montrer dans le dépôt'),
      h('button', { class: 'btn', onclick: e => { navigator.clipboard.writeText(t.segments.map(s => s.text).join('\n')); e.target.textContent = 'Copié'; } }, 'Copier le texte')),
    h('div', { class: 'segs' }, t.segments.map(s => h('p', {}, h('time', {}, clock(s.start)), h('span', {}, s.speaker && h('b', {}, s.speaker), s.text)))));
}

// --- écoute et correction des voix -----------------------------------------------------

// Lecture synchronisée avec l'audio ; un clic sur le nom d'une voix la corrige. Les corrections
// partent par lots vers le hub, qui réécrit l'historique, les exports et le dépôt.
async function viewLecture(my, arg) {
  const id = Number(arg);
  const t = await api(`api/transcripts/${id}`);
  if (my !== seq) return;
  const voices = t.voices.map(v => v.name);
  const color = name => `v${Math.max(0, voices.indexOf(name)) % 6}`;
  const segs = t.segments;            // { i, start, end, speaker, manual, text }
  const rows = [];
  const status = h('span', { class: 'lstatus muted' }, '');
  const say = (msg, cls) => { status.className = 'lstatus ' + (cls || 'muted'); status.textContent = msg; };
  const audio = t.media ? h('audio', { controls: true, preload: 'metadata', src: `api/transcripts/${id}/media` }) : null;
  if (audio) audio.addEventListener('error', () => say('Audio introuvable (fichier déplacé ou supprimé ?)', 'warn'));

  // --- corrections en attente : envoyées 0,7 s après la dernière, une requête à la fois
  const pending = new Map(), confirmed = new Map(); // rang → voix voulue ; rang → voix enregistrée
  let timer = null, busy = false;
  const paint = k => {
    const s = segs[k], b = rows[k].querySelector('.vx');
    b.textContent = s.speaker || '—';
    b.className = 'vx ' + (s.speaker ? color(s.speaker) : 'none') + (s.manual ? ' manual' : '');
    b.title = s.manual ? 'Corrigée à la main · clic : voix suivante' : 'Clic : voix suivante · Maj+clic : même voix jusqu\'ici';
  };
  const setVoice = (k, name) => {
    const s = segs[k];
    if (s.speaker === name && s.manual) return;
    if (!pending.has(k) && !confirmed.has(k)) confirmed.set(k, { speaker: s.speaker, manual: s.manual });
    s.speaker = name; s.manual = true; pending.set(k, name); paint(k);
    clearTimeout(timer); timer = setTimeout(flush, 700);
    say(`${pending.size} correction(s) à enregistrer…`);
  };
  async function post(body, keepalive) {
    let r;
    try { r = await fetch(`api/transcripts/${id}/voices`, { method: 'POST', keepalive, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }); }
    catch (e) { throw new Error('hub arrêté : menu vocscript › Ouvrir le hub, puis recharge la page'); }
    const j = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(j.error || `erreur ${r.status}`);
    return j;
  }
  async function flush(keepalive) {
    clearTimeout(timer);
    if (busy) { timer = setTimeout(flush, 300); return; }
    if (!pending.size) return;
    const batch = [...pending.entries()];
    pending.clear(); busy = true;
    try {
      const r = await post({ set: batch.map(([k, name]) => ({ i: segs[k].i, start: segs[k].start, speaker: name })) }, keepalive);
      batch.forEach(([k]) => { if (!pending.has(k)) confirmed.delete(k); });
      drawVoices(r.voices);
      say(`Enregistré (${batch.length} ligne${batch.length > 1 ? 's' : ''})`, 'ok');
    } catch (e) {
      // retour à la dernière voix enregistrée
      batch.forEach(([k]) => { if (!pending.has(k) && confirmed.has(k)) { Object.assign(segs[k], confirmed.get(k)); confirmed.delete(k); paint(k); } });
      say('Non enregistré : ' + e.message, 'warn');
    } finally { busy = false; }
  }
  window.addEventListener('pagehide', () => flush(true), { once: true });
  window.addEventListener('hashchange', () => flush(), { once: true });

  // --- voix : légende, renommage, ajout
  const legend = h('div', { class: 'voices' });
  function drawVoices(counts) {
    const n = Object.fromEntries((counts || []).map(v => [v.name, v.lines]));
    if (counts) for (const v of counts) if (!voices.includes(v.name)) voices.push(v.name);
    set(legend, voices.map((name, k) => h('span', { class: `vchip ${color(name)}` },
      h('kbd', {}, String(k + 1)), name, h('small', {}, n[name] != null ? ` · ${n0(n[name])}` : ''),
      h('button', { class: 'x', title: `Renommer « ${name} » partout`, onclick: () => rename(name) }, icon('pencil')))),
    h('button', { class: 'btn small', onclick: () => {
      let k = 1; while (voices.includes(`Voix ${k}`)) k++;
      voices.push(`Voix ${k}`); drawVoices(lastCounts);
    } }, '+ voix'), status);
    lastCounts = counts || lastCounts;
  }
  let lastCounts = t.voices;
  async function rename(from) {
    const to = (prompt(`Nouveau nom pour « ${from} » (toutes ses lignes) :`, from === 'Voix 1' || from === 'Voix 2' ? '' : from) || '').trim();
    if (!to || to === from) return;
    if (voices.includes(to) && !confirm(`« ${to} » existe déjà : réunir les deux voix sous ce nom ?`)) return;
    await flush();
    if (!segs.some(s => s.speaker === from)) {   // voix ajoutée, pas encore employée
      voices[voices.indexOf(from)] = to; drawVoices(lastCounts); return;
    }
    try {
      const r = await post({ rename: { from, to } });
      segs.forEach(s => { if (s.speaker === from) s.speaker = to; });
      const extra = voices.filter(v => v !== from && !r.voices.some(x => x.name === v));
      voices.splice(0, voices.length, ...r.voices.map(v => v.name), ...extra);
      drawVoices(r.voices); segs.forEach((_, k) => paint(k));
      say(`« ${from} » s'appelle maintenant « ${to} »`, 'ok');
    } catch (e) { say('Non enregistré : ' + e.message, 'warn'); }
  }

  // --- lignes
  let anchor = null, cur = null;
  const seek = k => { if (audio) { audio.currentTime = segs[k].start + 0.01; } mark(k); };
  const mark = k => {
    if (cur != null && rows[cur]) rows[cur].classList.remove('active');
    cur = k; rows[k].classList.add('active');
  };
  segs.forEach((s, k) => {
    const vx = h('button', { class: 'vx', onclick: e => {
      if (e.shiftKey && anchor != null && anchor !== k) {
        const name = segs[anchor].speaker || voices[0];
        const [a, b] = anchor < k ? [anchor, k] : [k, anchor];
        for (let j = a; j <= b; j++) if (!rows[j].classList.contains('hidden')) setVoice(j, name);
      } else {
        const next = voices.length ? voices[(voices.indexOf(s.speaker) + 1) % voices.length] : 'Voix 1';
        if (!voices.length) { voices.push(next); drawVoices(lastCounts); }
        setVoice(k, next);
      }
      anchor = k; mark(k);
    } });
    rows.push(h('p', { class: 'lseg' },
      h('a', { class: 'ts', href: '#', onclick: e => { e.preventDefault(); seek(k); audio && audio.play(); } }, clock(s.start)),
      vx,
      h('span', { class: 'tx', onclick: () => seek(k) }, s.text)));
    paint(k);
  });

  // --- lecture : surlignage et défilement
  const follow = h('input', { type: 'checkbox', checked: true });
  const startAt = segs.map(s => s.start);
  const at = x => { let lo = 0, hi = startAt.length - 1, r = -1; while (lo <= hi) { const m = (lo + hi) >> 1; if (startAt[m] <= x) { r = m; lo = m + 1; } else hi = m - 1; } return r; };
  if (audio) audio.addEventListener('timeupdate', () => {
    const k = at(audio.currentTime);
    if (k < 0 || k === cur) return;
    mark(k);
    if (follow.checked && !audio.paused) rows[k].scrollIntoView({ block: 'center', behavior: 'smooth' });
  });
  const rate = h('select', { onchange: e => { if (audio) audio.playbackRate = Number(e.target.value); } },
    ['0.75', '1', '1.25', '1.5', '2'].map(v => h('option', { value: v, selected: v === '1' }, v.replace('.', ',') + '×')));
  const search = h('input', { type: 'search', placeholder: 'Rechercher…', style: 'max-width:240px' });
  search.addEventListener('input', debounce(() => {
    const q = search.value.trim().toLowerCase();
    rows.forEach((r, k) => r.classList.toggle('hidden', !!q && !segs[k].text.toLowerCase().includes(q) && !(segs[k].speaker || '').toLowerCase().includes(q)));
  }));

  // --- clavier : 1…9 voix de la ligne en cours, espace lecture/pause
  const onKey = e => {
    if (my !== seq) { document.removeEventListener('keydown', onKey); return; }
    if (e.target.closest && e.target.closest('input, select, textarea') || e.metaKey || e.ctrlKey || e.altKey) return;
    if (e.key === ' ' && audio) { e.preventDefault(); audio.paused ? audio.play() : audio.pause(); return; }
    const n = Number(e.key);
    if (n >= 1 && n <= voices.length && cur != null) { e.preventDefault(); setVoice(cur, voices[n - 1]); anchor = cur; }
  };
  document.addEventListener('keydown', onKey);
  // le hub s'arrête après 30 min sans requête : signe de vie pendant l'écoute
  const ping = setInterval(() => {
    if (my !== seq) clearInterval(ping);
    else if (document.visibilityState === 'visible' || (audio && !audio.paused)) fetch('api/meta').catch(() => {});
  }, 4 * 60 * 1000);

  drawVoices(t.voices);
  const bar = h('div', { class: 'card lbar' },
    h('div', { class: 'row wrap' }, h('a', { href: `#transcripts/${id}`, class: 'muted' }, '← Transcript'),
      h('h1', { style: 'margin:0;flex:1' }, t.title || '(sans sujet)'), h('span', { class: 'muted small' }, `${t.date} · ${durS(t.duration_s)}`)),
    audio || h('div', { class: 'note warn' }, 'Pas d\'audio conservé pour ce transcript.'),
    h('div', { class: 'row wrap', style: 'margin-top:8px' }, search, h('label', { class: 'muted small' }, 'Vitesse ', rate),
      h('label', { class: 'muted small' }, follow, ' Suivre la lecture')),
    legend,
    h('p', { class: 'hint muted small' }, 'Clic sur un nom : voix suivante. Maj+clic : la même voix jusqu\'à la ligne cliquée avant. Touches 1, 2… : voix de la ligne surlignée. Espace : lecture/pause. Le crayon : renommer une voix partout (« Alice », « Moi »). Enregistré tout seul.'));
  set(main, h('div', { class: 'lecture' }, bar, h('div', { class: 'card lsegs' }, rows)));
}

// --- dictées ------------------------------------------------------------------

async function viewDictations(my) {
  const body = h('tbody');
  const search = h('input', { type: 'search', placeholder: 'Rechercher dans les dictées…' });
  const load = async () => {
    let r;
    try { r = await api(`api/dictations?q=${encodeURIComponent(search.value.trim())}`); } catch (e) { set(body, h('tr', {}, h('td', { colspan: 4 }, failed(e)))); return; }
    if (my !== seq) return;
    set(body, ...(r.dictations.length ? r.dictations.map(d => h('tr', {},
      h('td', { class: 'n' }, d.date.slice(0, 16)),
      h('td', { class: 'n' }, d.app || '—'),
      h('td', {}, d.text, d.raw && h('div', { class: 'raw' }, 'Brut : ', d.raw)),
      h('td', { class: 'n' }, `${d.words} mots · ${(d.duration_ms / 1000).toFixed(1).replace('.', ',')} s`)))
      : [h('tr', {}, h('td', { colspan: 4, class: 'empty' }, 'Aucune dictée'))]));
  };
  search.addEventListener('input', debounce(load));
  set(main, h('h1', {}, 'Dictées'), h('p', { class: 'sub' }, 'Les 300 dernières dictées au curseur (touche Fn). « Brut » apparaît quand le post-traitement a modifié le texte.'),
    h('div', { class: 'card' }, search, h('table', { style: 'margin-top:10px' },
      h('thead', {}, h('tr', {}, ['Date', 'Application', 'Texte', 'Volume'].map(x => h('th', {}, x)))), body)));
  await load();
}

// --- mots et corrections ------------------------------------------------------------------

async function viewWords(my, q0) {
  const input = h('input', { type: 'search', placeholder: 'Un mot ou un nom : kubernetis, Kerberoasting…', value: q0 || '' });
  const result = h('div'), dictBox = h('div'), testOut = h('div');
  const drawDict = d => {
    const reps = Object.entries(d.replacements);
    const auto = {}, autoDate = {};
    for (const l of d.learned || []) { auto[l.wrong.toLowerCase()] = l.right; autoDate[l.wrong.toLowerCase()] = l.date.slice(0, 10); }
    set(dictBox, 
      h('h2', {}, `Remplacements (${reps.length})`),
      reps.length ? h('div', { class: 'kv' }, reps.map(([a, b]) => [h('code', {}, a), h('span', { class: 'arrow' }, '→'),
        h('span', {}, b, auto[a] === b && h('span', { class: 'muted small', title: 'Appris d\'une correction faite après une dictée' }, ` · appris le ${autoDate[a]}`)),
        h('button', { class: 'x', title: 'Supprimer', onclick: () => edit({ op: 'del_replacement', from: a }) }, icon('close'))]))
        : h('p', { class: 'muted' }, 'Aucun remplacement.'),
      h('h2', { style: 'margin-top:18px' }, `Vocabulaire (${d.vocabulary.length})`),
      d.vocabulary.length ? h('div', { class: 'chips' }, d.vocabulary.map(v => h('span', { class: 'chip' }, v, ' ',
        h('button', { class: 'x', title: 'Supprimer', onclick: () => edit({ op: 'del_vocabulary', from: v }) }, icon('close')))))
        : h('p', { class: 'muted' }, 'Aucun terme.'),
      h('p', { class: 'muted small', style: 'margin-top:14px' }, 'Fichier : ', h('code', {}, d.path), ' — pris en compte dès la dictée suivante.'));
  };
  const edit = async op => {
    try { drawDict(await api('api/dictionary', op)); if (input.value.trim()) look(); } catch (e) { dictBox.prepend(failed(e)); }
  };
  const look = async () => {
    const q = input.value.trim();
    history.replaceState(null, '', q ? `#mots/${encodeURIComponent(q)}` : '#mots');
    if (!q) { set(result, ); return; }
    let r;
    try { r = await api(`api/words?q=${encodeURIComponent(q)}`); } catch (e) { set(result, failed(e)); return; }
    if (my !== seq || q !== input.value.trim()) return;
    const good = h('input', { type: 'text', placeholder: 'Bonne graphie (ex. Mahefa)', style: 'max-width:240px' });
    const fixRow = wrong => h('div', { class: 'row wrap', style: 'margin:6px 0' },
      h('span', {}, 'Remplacer ', h('code', {}, wrong), ' par'), good,
      h('button', { class: 'btn primary', onclick: () => good.value.trim() && edit({ op: 'add_replacement', from: wrong, to: good.value.trim() }) }, 'Toujours corriger'));
    set(result, 
      h('div', { class: 'card', style: 'margin-top:14px' },
        h('h2', {}, `« ${r.query} » : ${r.total} occurrence${r.total > 1 ? 's' : ''}`),
        r.total > 0 && h('div', { class: 'row wrap' }, Object.entries(r.by_kind).map(([k, n]) => h('span', { class: `tag k-${k}` }, `${KINDS[k] || k} : ${n}`))),
        r.dictionary.becomes ? h('div', { class: 'note ok' }, 'Le dictionnaire le corrige déjà en ', h('b', {}, r.dictionary.becomes), '.')
          : r.dictionary.in_vocabulary ? h('div', { class: 'note ok' }, 'Ce terme est dans le vocabulaire : Whisper le connaît et sa casse est rétablie.')
          : h('div', { class: 'note' }, 'Pas encore dans le dictionnaire.'),
        h('h2', { style: 'margin-top:14px' }, 'Corriger'),
        fixRow(r.query),
        h('div', { class: 'row wrap' }, h('span', { class: 'muted' }, 'ou, si la graphie est la bonne :'),
          h('button', { class: 'btn', onclick: () => edit({ op: 'add_vocabulary', from: r.query }) }, 'Ajouter au vocabulaire')),
        h('p', { class: 'muted small' }, 'Un remplacement corrige les prochaines transcriptions (insensible à la casse). Le vocabulaire oriente Whisper et rattrape les graphies proches.')),
      r.variants.length > 0 && h('div', { class: 'card', style: 'margin-top:14px' },
        h('h2', {}, 'Graphies voisines dans l\'historique'),
        h('p', { class: 'muted small' }, 'Ce que Whisper a peut-être écrit à la place. Cliquez pour l\'examiner.'),
        h('div', { class: 'chips' }, r.variants.map(v => h('a', { class: 'chip', href: `#mots/${encodeURIComponent(v.form)}`, title: `ressemblance ${v.similarity} %` }, `${v.form} · ${v.n}`)))),
      r.contexts.length > 0 && h('div', { class: 'card', style: 'margin-top:14px' },
        h('h2', {}, `En contexte${r.total > r.contexts.length ? ` (${r.contexts.length} premières)` : ''}`),
        r.contexts.map(c => h('div', { class: 'ctx' },
          h('div', { class: 'm' }, tag(c.kind), h('span', {}, c.date.slice(0, 16)),
            c.kind !== 'dictee' && h('a', { href: `#transcripts/${c.id}` }, 'ouvrir')),
          h('div', {}, '…', c.before, h('mark', {}, c.hit), c.after, '…')))));
  };
  input.addEventListener('input', debounce(look, 300));
  const testIn = h('textarea', { rows: 2, placeholder: 'Tapez une phrase comme Whisper l\'écrirait : « on lance blood hound »' });
  testIn.addEventListener('input', debounce(async () => {
    if (!testIn.value.trim()) { set(testOut, ); return; }
    try {
      const r = await api('api/dictionary/test', { text: testIn.value });
      set(testOut, h('div', { class: 'note ' + (r.changed ? 'ok' : '') }, r.changed ? r.out : 'Aucune correction appliquée.'));
    } catch (e) { set(testOut, failed(e)); }
  }, 300));
  set(main, h('h1', {}, 'Mots & corrections'),
    h('p', { class: 'sub' }, 'Vérifier comment un mot est transcrit, et le corriger une fois pour toutes.'),
    h('div', { class: 'grid two' },
      h('div', {}, h('div', { class: 'card' }, h('h2', {}, 'Comment ce mot est-il transcrit ?'), input), result),
      h('div', {}, h('div', { class: 'card' }, dictBox),
        h('div', { class: 'card', style: 'margin-top:14px' }, h('h2', {}, 'Essayer le dictionnaire'), testIn, testOut))));
  try { drawDict(await api('api/dictionary')); } catch (e) { set(dictBox, failed(e)); }
  if (q0) await look();
}

// --- fenêtre de l'app : pont natif ------------------------------------------------------
// Dans la fenêtre de vocscript (pas dans un navigateur), la page parle au processus de l'app
// par window.ipc : autorisations macOS, relance, dossiers. L'app répond par vsNative.*.

const NATIVE = !!(window.ipc && window.ipc.postMessage);
const native = (cmd, o = {}) => { if (NATIVE) window.ipc.postMessage(JSON.stringify({ cmd, ...o })); };
let SYS = null;            // dernier état envoyé par l'app (autorisations, modèle…)
const sysWaiters = [];
window.vsNative = {
  state(s) {
    SYS = s;
    updateNavBadges();
    for (const f of sysWaiters.splice(0)) f(s);
    if (typeof onSys === 'function') onSys(s);
  },
  dictated(d) { if (typeof onDictated === 'function') onDictated(d.text); },
  toast(t) { toast(t.error || t.text, !!t.error); },
};
let onSys = null, onDictated = null;
function toast(msg, err) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.className = 'on' + (err ? ' err' : '');
  clearTimeout(toast.t);
  toast.t = setTimeout(() => { t.className = err ? 'err' : ''; }, err ? 5000 : 2400);
}
// Glisser la fenêtre par la barre latérale ou la barre du haut (pas de barre de titre visible).
document.addEventListener('mousedown', e => {
  if (e.button === 0 && e.target.closest('[data-drag]') && !e.target.closest('button, a, input, select')) native('drag');
});
async function post(path, body) {
  const r = await fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j.error || `erreur ${r.status}`);
  return j;
}

// Icônes de la barre latérale (tracés fixes, style SF Symbols).
const NAV_ICONS = {
  vue: '<path d="M3 13h4v5H3zM8 8h4v10H8zM13 3h4v15h-4z"/>',
  ecoute: '<path d="M6 13a6 6 0 1 1 9.5 4.9c-1 .7-1.5 1.6-1.5 2.6M9 12a3 3 0 1 1 5 2.2"/>',
  transcripts: '<path d="M5 2.5h7l3.5 3.5v11.5h-10.5z"/><path d="M8 9h5M8 12h5M8 15h3"/>',
  dictees: '<rect x="7.5" y="2" width="5" height="10" rx="2.5"/><path d="M4.5 9.5a5.5 5.5 0 0 0 11 0M10 15v3"/>',
  mots: '<path d="M3 16l5-12 5 12M5 11.5h6M14 9l3 3-6 6h-3v-3z"/>',
  general: '<circle cx="10" cy="10" r="2.6"/><path d="M10 2.5v2.2M10 15.3v2.2M2.5 10h2.2M15.3 10h2.2M4.7 4.7l1.6 1.6M13.7 13.7l1.6 1.6M4.7 15.3l1.6-1.6M13.7 6.3l1.6-1.6"/>',
  dictee: '<rect x="2.5" y="5" width="15" height="10" rx="2"/><path d="M5.5 8h1M8.5 8h1M11.5 8h1M14 8h.5M6 12h8"/>',
  enregistrement: '<circle cx="10" cy="10" r="7.5"/><circle cx="10" cy="10" r="3.5" fill="currentColor"/>',
  transcription: '<path d="M3 5h14M3 9h14M3 13h9M3 17h6"/>',
  modeles: '<path d="M10 2.5l7 4v7l-7 4-7-4v-7z"/><path d="M3 6.5l7 4 7-4M10 10.5v7"/>',
  autorisations: '<path d="M10 2.5l6.5 2.5v5c0 4-3 6.5-6.5 7.5-3.5-1-6.5-3.5-6.5-7.5V5z"/><path d="M7.2 10l2 2 3.6-3.8"/>',
  confidentialite: '<rect x="4" y="9" width="12" height="8.5" rx="1.8"/><path d="M6.8 9V6.5a3.2 3.2 0 0 1 6.4 0V9"/>',
  avance: '<path d="M4 6h6M14 6h2M4 14h2M10 14h6"/><circle cx="12" cy="6" r="2"/><circle cx="8" cy="14" r="2"/>',
  apropos: '<circle cx="10" cy="10" r="7.5"/><path d="M10 9v5M10 6.2v.1"/>',
};
const navSvg = k => `<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${NAV_ICONS[k] || ''}</svg>`;

function buildNav() {
  const nav = document.getElementById('nav');
  const groups = [
    ['Activité', [['vue', 'Vue d\'ensemble', 'vue'], ['transcripts', 'Transcriptions', 'transcripts'], ['dictees', 'Dictées', 'dictees'],
      ['ecoute', 'Écoute continue', 'ecoute'], ['mots', 'Dictionnaire', 'mots']]],
  ];
  if (META.app) groups.push(['Réglages', [['reglages/general', 'Général', 'general'], ['reglages/dictee', 'Dictée', 'dictee'],
    ['reglages/enregistrement', 'Enregistrement', 'enregistrement'], ['reglages/transcription', 'Transcription', 'transcription'],
    ['modeles', 'Modèles', 'modeles'], ['autorisations', 'Autorisations', 'autorisations'],
    ['reglages/confidentialite', 'Confidentialité', 'confidentialite'], ['reglages/avance', 'Avancé', 'avance']]],
    ['', [['apropos', 'À propos', 'apropos']]]);
  nav.replaceChildren();
  for (const [g, items] of groups) {
    if (g) nav.append(h('div', { class: 'grp' }, g));
    else nav.append(h('div', { class: 'grp' }, ' '));
    for (const [href, label, ic] of items) {
      const a = h('a', { href: '#' + href, 'data-k': href });
      a.innerHTML = navSvg(ic);
      a.append(document.createTextNode(label));
      nav.append(a);
    }
  }
}
function updateNavBadges() {
  if (!SYS) return;
  const missing = SYS.mic !== 'granted' || !SYS.ax || (SYS.globe.uses_fn && !SYS.globe.ok);
  navBadge('autorisations', missing, 'Autorisation manquante');
  navBadge('apropos', !!SYS.update_available && !SYS.update_installed, 'Mise à jour disponible');
}
function navBadge(k, on, title) {
  const a = document.querySelector(`#nav a[data-k="${k}"]`);
  if (!a) return;
  const b = a.querySelector('.badge');
  if (on && !b) a.append(h('span', { class: 'badge', title }));
  if (!on && b) b.remove();
}
// Relance demandée mais différée : dictée ou enregistrement en cours, ou conversation écoutée pas
// encore déposée (la relance attend son dépôt, qui peut prendre plusieurs minutes).
function relaunchBanner(s) {
  if (!s?.relaunch_pending) return null;
  const when = s.relaunch_wait === 'listen' ? 'après le dépôt de la conversation écoutée en cours' : 'dès qu\'aucune dictée n\'est en cours';
  const what = s.update_installed ? `Version ${s.update_installed} installée : relance de vocscript ${when}…` : `Relance de vocscript ${when}…`;
  return h('div', { class: 'banner' }, h('div', { class: 'grow' }, what));
}

// --- réglages ------------------------------------------------------------------------

let SETTINGS = null;
async function loadSettings() { SETTINGS = await api('api/settings'); return SETTINGS; }
let restartBanner = false;

function sw(key, v, onchange) {
  const i = h('input', { type: 'checkbox', role: 'switch', 'aria-label': key });
  i.checked = !!v;
  i.addEventListener('change', () => onchange(i.checked));
  return h('label', { class: 'switch' }, i, h('span'));
}
function sel(options, v, onchange) {
  const s = h('select', {}, options.map(([val, lab]) => h('option', { value: val }, lab)));
  s.value = v ?? '';
  s.addEventListener('change', () => onchange(s.value));
  return s;
}
function txt(v, onchange, { placeholder = '', wide = false, type = 'text', min, max, step } = {}) {
  const i = h('input', { type, placeholder, class: wide ? 'wide' : '', min, max, step });
  i.value = v ?? '';
  i.addEventListener('change', () => onchange(type === 'number' ? Number(i.value) : i.value.trim()));
  return i;
}
async function saveSetting(key, value) {
  try {
    const r = await post('api/settings', { changes: { [key]: value } });
    SETTINGS.values[key] = value;
    native('settings');
    if (r.restart) { restartBanner = true; showRestart(); }
    toast('Réglage enregistré');
  } catch (e) {
    toast(e.message, true);
    route();
  }
}
function showRestart() {
  const holder = document.getElementById('restart');
  if (!holder || !restartBanner) return;
  set(holder, h('div', { class: 'banner' }, h('div', { class: 'grow' }, 'Certains changements s\'appliquent après une relance de vocscript.'),
    h('button', { class: 'btn primary', onclick: () => { native('relaunch', { page: location.hash.slice(1) }); toast('Relance dès que vocscript est au repos…'); } }, 'Relancer maintenant')));
}
function srow(label, help, ctl) {
  return h('div', { class: 'srow' }, h('div', { class: 'lab' }, h('b', {}, label), help && h('small', {}, help)), h('div', { class: 'ctl' }, ctl));
}
// Skill « vocscript-depot » : apprend à vos agents IA (Claude Code, Codex…) où lire le dépôt.
// Installé seulement sur clic, dans le dossier de skills de chaque agent présent.
function skillRow() {
  const status = h('small', {}, 'Vérification…');
  const ctl = h('div', { class: 'row' });
  const row = h('div', { class: 'srow' },
    h('div', { class: 'lab' }, h('b', {}, 'Skill pour vos agents IA'),
      h('small', {}, 'Apprend à Claude Code, Codex et aux autres agents où trouver vos transcriptions et comment les lire.'), status),
    h('div', { class: 'ctl' }, ctl));
  const render = s => {
    const present = s.agents.filter(a => a.present && !a.foreign).map(a => a.agent);
    const inst = s.agents.filter(a => a.installed).map(a => a.agent);
    const act = (action, label, primary) => h('button', { class: 'btn' + (primary ? ' primary' : ''), onclick: async e => {
      e.target.disabled = true;
      try { render(await post('api/skill', { action })); toast(action === 'install' ? 'Skill installé' : 'Skill retiré'); }
      catch (err) { toast(err.message, true); e.target.disabled = false; }
    } }, label);
    if (!s.depot) { status.textContent = 'Activez d\'abord le dépôt des transcriptions.'; set(ctl); return; }
    if (inst.length) {
      status.textContent = `Installé pour : ${inst.join(', ')}.` + (s.up_to_date ? '' : ' Une mise à jour est disponible.');
      set(ctl, !s.up_to_date && act('install', 'Mettre à jour', true), act('uninstall', 'Retirer'));
    } else if (present.length) {
      status.textContent = `Agents trouvés : ${present.join(', ')}.`;
      set(ctl, act('install', 'Installer', true));
    } else {
      status.textContent = 'Aucun agent IA trouvé sur ce Mac (Claude Code, Codex…).';
      set(ctl);
    }
  };
  api('api/skill').then(render).catch(e => { status.textContent = e.message; });
  return row;
}
const group = (title, ...rows) => [title && h('div', { class: 'group-t' }, title), h('div', { class: 'group' }, rows)];

const SETTINGS_PAGES = {
  general: ['Général', 'Langue, lancement, présentation.', (v, S) => [
    group(null,
      srow('Langue parlée', 'Langue de la reconnaissance. « Détection automatique » choisit pour chaque prise.',
        sel([['fr', 'Français'], ['en', 'Anglais'], ['de', 'Allemand'], ['es', 'Espagnol'], ['it', 'Italien'], ['pt', 'Portugais'], ['nl', 'Néerlandais'], ['auto', 'Détection automatique']],
          v['general.language'], x => saveSetting('general.language', x))),
      srow('Lancer vocscript à l\'ouverture de session', 'vocscript démarre avec le Mac, discrètement dans la barre des menus.',
        sw('login', SYS?.login, on => native('login', { on }))),
      srow('Sons', 'Petit son au début et à la fin d\'une dictée.', sw('sounds', v['dictation.sounds'], x => saveSetting('dictation.sounds', x))),
      srow('Bulle d\'état', 'Bulle en bas de l\'écran pendant la dictée (niveau du micro, état).', sw('overlay', v['dictation.overlay'], x => saveSetting('dictation.overlay', x))),
      srow('Rappel sur appui isolé', 'Un appui bref sur la touche affiche un rappel : on voit qu\'elle a été reçue.', sw('tap', v['dictation.tap_hint'], x => saveSetting('dictation.tap_hint', x)))),
  ]],
  dictee: ['Dictée', 'Touche, raccourcis et insertion du texte.', (v, S) => [
    group('Déclenchement',
      srow('Touche de dictée', 'Maintenir pour dicter ; double appui pour les mains libres.',
        sel([['fn', 'Fn (Globe)'], ['right_option', '⌥ droite'], ['right_command', '⌘ droite'], ['right_control', '⌃ droite'], ['right_shift', '⇧ droite'], ['', 'Aucune']],
          v['dictation.trigger_key'], x => saveSetting('dictation.trigger_key', x))),
      srow('Délai du double appui', 'En millisecondes. Augmentez si vos doubles appuis ne sont pas reconnus.',
        txt(v['dictation.double_tap_ms'], x => saveSetting('dictation.double_tap_ms', x), { type: 'number', min: 150, max: 1000, step: 10 })),
      srow('Mode Enregistrement', '« fn+space » : touche de dictée + Espace. Ou un raccourci (ex. ctrl+alt+r). Vide : désactivé.',
        txt(v['dictation.record_hotkey'], x => saveSetting('dictation.record_hotkey', x), { placeholder: 'désactivé' })),
      srow('Raccourci supplémentaire', 'Facultatif (ex. alt+space) : maintenir = dicter, appui bref = mains libres.',
        txt(v['dictation.hotkey'], x => saveSetting('dictation.hotkey', x), { placeholder: 'aucun' })),
      srow('Mode commande', 'Instruction vocale appliquée au texte sélectionné. Nécessite un LLM local (Avancé).',
        txt(v['dictation.command_hotkey'], x => saveSetting('dictation.command_hotkey', x), { placeholder: 'aucun' }))),
    group('Insertion',
      srow('Insérer le texte', 'Coller (le presse-papiers est restauré), taper le texte, ou seulement le copier.',
        sel([['paste', 'Coller au curseur'], ['type', 'Taper le texte'], ['clipboard', 'Copier seulement']], v['dictation.insert'], x => saveSetting('dictation.insert', x))),
      srow('Restaurer le presse-papiers', null, sw('rc', v['dictation.restore_clipboard'], x => saveSetting('dictation.restore_clipboard', x))),
      srow('Profil de nettoyage', 'Mise en forme appliquée au texte dicté.',
        sel(S.profiles.map(p => [p, p]), v['dictation.profile'], x => saveSetting('dictation.profile', x))),
      srow('Apprendre de mes corrections', 'Un mot corrigé juste après la dictée est ajouté au dictionnaire.',
        sw('learn', v['dictation.learn_corrections'], x => saveSetting('dictation.learn_corrections', x)))),
    group('Micro',
      srow('Micro', 'Fragment du nom du micro (ex. « MacBook »). Vide : micro par défaut du système.',
        txt(v['dictation.input_device'], x => saveSetting('dictation.input_device', x), { placeholder: 'micro du système' })),
      srow('Garder le micro ouvert', 'Démarrage instantané de la dictée ; l\'indicateur de micro de macOS reste allumé.',
        sw('kmo', v['dictation.keep_mic_open'], x => saveSetting('dictation.keep_mic_open', x)))),
    group('Nettoyage du texte',
      srow('Retirer les hésitations', '« euh », « bah », « hum »…', sw('fill', v['cleanup.remove_fillers'], x => saveSetting('cleanup.remove_fillers', x))),
      srow('Commandes vocales', '« nouvelle ligne », « nouveau paragraphe », « efface ça ».', sw('vc', v['cleanup.voice_commands'], x => saveSetting('cleanup.voice_commands', x))),
      srow('Ponctuation dictée', '« virgule », « point d\'interrogation »…', sw('sp', v['cleanup.spoken_punctuation'], x => saveSetting('cleanup.spoken_punctuation', x)))),
  ]],
  enregistrement: ['Enregistrement', 'Réunions et notes vocales (Fn + Espace).', (v) => [
    group(null,
      srow('Pastille discrète', 'L\'enregistrement s\'affiche en petite pastille, agrandissable.', sw('disc', v['recorder.discreet'], x => saveSetting('recorder.discreet', x))),
      srow('Masquer des partages d\'écran', 'Le panneau n\'apparaît pas dans les captures ni les visios.', sw('hide', v['recorder.hide_from_capture'], x => saveSetting('recorder.hide_from_capture', x))),
      srow('Transcription en direct', 'Le texte apparaît pendant l\'enregistrement.', sw('live', v['recorder.live'], x => saveSetting('recorder.live', x))),
      srow('Durée maximale', 'En minutes.', txt(v['recorder.max_minutes'], x => saveSetting('recorder.max_minutes', x), { type: 'number', min: 5, max: 720 })),
      srow('Compte rendu', 'Rédigé par le LLM local à la fin (Avancé).',
        sel([['resume', 'Résumé'], ['actions', 'Actions à mener'], ['chapitres', 'Chapitres'], ['', 'Aucun']], v['recorder.summary'], x => saveSetting('recorder.summary', x)))),
    group('Dossiers',
      srow('Enregistrements', 'Audio et exports, un dossier par enregistrement.',
        h('div', { class: 'row' }, txt(v['recorder.dir'], x => saveSetting('recorder.dir', x), { placeholder: '~/Documents/vocscript', wide: true }),
          NATIVE && h('button', { class: 'btn', onclick: () => native('open', { what: 'recordings' }) }, 'Ouvrir'))),
      srow('Dépôt des transcriptions', 'Un fichier texte par enregistrement, lisible par vos outils (agents IA, scripts).',
        h('div', { class: 'row' }, txt(v['recorder.depot'], x => saveSetting('recorder.depot', x), { placeholder: 'désactivé', wide: true }),
          NATIVE && h('button', { class: 'btn', onclick: () => native('open', { what: 'depot' }) }, 'Ouvrir')))),
    group('Agents IA', skillRow()),
  ]],
  transcription: ['Transcription', 'Fichiers, réunions et écoute continue.', (v, S) => [
    group(null,
      srow('Formats exportés', null, h('div', {}, S.formats.map(f => {
        const c = h('input', { type: 'checkbox' });
        c.checked = (v['transcribe.formats'] || []).includes(f);
        c.addEventListener('change', () => {
          const cur = new Set(v['transcribe.formats'] || []);
          c.checked ? cur.add(f) : cur.delete(f);
          saveSetting('transcribe.formats', S.formats.filter(x => cur.has(x)));
        });
        return h('label', { class: 'chk' }, c, f.toUpperCase());
      }))),
      srow('Séparer les voix (diarisation)', 'Qui parle ? Nécessite les modèles de diarisation (Modèles). Plus lent.',
        sw('dia', v['transcribe.diarize'], x => saveSetting('transcribe.diarize', x))),
      srow('Détection de la parole (VAD)', 'Ignore les silences et limite les hallucinations.', sw('vad', v['general.vad'], x => saveSetting('general.vad', x))),
      srow('Accélération Metal', 'Utilise le GPU de la puce Apple.', sw('gpu', v['general.use_gpu'], x => saveSetting('general.use_gpu', x)))),
    group('Écoute continue',
      srow('Micro de l\'écoute', 'Vide : micro par défaut.', txt(v['listen.input_device'], x => saveSetting('listen.input_device', x), { placeholder: 'micro du système' })),
      srow('Fin d\'une conversation', 'Silence, en minutes, qui clôt une conversation.',
        txt(v['listen.gap_minutes'], x => saveSetting('listen.gap_minutes', x), { type: 'number', min: 0.5, max: 60, step: 0.5 }))),
  ]],
  confidentialite: ['Confidentialité', 'Tout reste sur ce Mac.', (v) => [
    h('div', { class: 'banner' }, h('div', { class: 'grow' }, 'La reconnaissance vocale tourne sur ce Mac. Aucun compte, aucune télémétrie. Seuls le téléchargement des modèles et la recherche des mises à jour sortent sur Internet.')),
    group(null,
      srow('Mode local strict', 'Refuse toute connexion vers un hôte non local (LLM, webhooks, URL). La recherche des mises à jour a son propre réglage, juste en dessous.', sw('lo', v['general.local_only'], x => saveSetting('general.local_only', x))),
      srow('Rechercher les mises à jour', 'Une fois par jour, une seule requête à GitHub, qui ne reçoit que la version de vocscript (aucun identifiant). Une notification annonce une nouvelle version ; rien n\'est installé sans votre clic.',
        sw('maj', v['general.check_updates'], x => saveSetting('general.check_updates', x))),
      srow('Historique', 'Garde les dictées et transcriptions pour la recherche et les statistiques.', sw('hist', v['history.enabled'], x => saveSetting('history.enabled', x))),
      srow('Durée de conservation du texte', 'En jours ; 0 = sans limite.', txt(v['history.retention_days'], x => saveSetting('history.retention_days', x), { type: 'number', min: 0, max: 36500 })),
      srow('Durée de conservation de l\'audio', 'En jours ; 0 = sans limite.', txt(v['history.audio_retention_days'], x => saveSetting('history.audio_retention_days', x), { type: 'number', min: 0, max: 36500 }))),
  ]],
  avance: ['Avancé', 'LLM local, fichiers de configuration, journal.', (v) => [
    group('LLM local (facultatif)',
      srow('Activer', 'Mise en forme, mode commande et comptes rendus par un LLM local (Ollama, LM Studio).', sw('llm', v['llm.enabled'], x => saveSetting('llm.enabled', x))),
      srow('Adresse', 'API compatible OpenAI.', txt(v['llm.base_url'], x => saveSetting('llm.base_url', x), { wide: true })),
      srow('Modèle', null, txt(v['llm.model'], x => saveSetting('llm.model', x), { wide: true }))),
    NATIVE && group('Fichiers',
      srow('Fichier de configuration', 'Tous les réglages, commentés (dossiers surveillés, webhooks, profils).', h('button', { class: 'btn', onclick: () => native('config') }, 'Ouvrir')),
      srow('Journal', 'Une ligne datée par événement, jamais le texte dicté.', h('button', { class: 'btn', onclick: () => native('open', { what: 'logs' }) }, 'Afficher')),
      srow('Dossier des données', 'Historique, dictionnaire, modèles.', h('button', { class: 'btn', onclick: () => native('open', { what: 'data' }) }, 'Afficher'))),
  ]],
};

async function viewSettings(my, which) {
  const page = SETTINGS_PAGES[which] || SETTINGS_PAGES.general;
  const S = await loadSettings();
  if (!SYS && NATIVE) { native('state'); await new Promise(r => { sysWaiters.push(r); setTimeout(r, 800); }); }
  if (my !== seq) return;
  set(main, h('div', { class: 'page-h' }, h('div', {}, h('h1', {}, page[0]), h('p', { class: 'sub' }, page[1]))),
    h('div', { id: 'restart' }), page[2](S.values, S));
  showRestart();
  onSys = which === 'general' ? (s => {
    const i = main.querySelector('input[aria-label="login"]');
    if (i && document.activeElement !== i) i.checked = !!s.login;
  }) : null;
}

// --- modèles --------------------------------------------------------------------------

const mb = n => n >= 1000 ? `${(n / 1000).toFixed(1).replace('.', ',')} Go` : `${n} Mo`;
async function viewModels(my) {
  const draw = async () => {
    const m = await api('api/models');
    if (my !== seq) return false;
    let busy = false;
    const row = (x, extra) => {
      const d = x.download;
      const dl = d && !d.done && !d.error;
      busy ||= dl;
      const pct = dl && d.total ? Math.round(d.got / d.total * 100) : 0;
      return h('div', { class: 'model' },
        h('div', {}, h('div', { class: 'nm' }, x.label || x.name,
          x.name === m.active && h('span', { class: 'tagx acc' }, 'Utilisé'),
          x.name === m.recommended && x.name !== m.active && h('span', { class: 'tagx' }, 'Conseillé pour ce Mac'),
          x.installed && x.name !== m.active && h('span', { class: 'tagx ok' }, 'Installé')),
          h('div', { class: 'ds' }, `${x.desc} · ${mb(x.size_mb)}`),
          d?.error && h('div', { class: 'note warn' }, d.error)),
        h('div', { class: 'row' }, extra ? extra(x, dl) : [
          !x.installed && h('button', { class: 'btn' + (x.name === m.recommended ? ' primary' : ''), disabled: dl, onclick: () => post('api/models/download', { name: x.name }).then(draw).catch(e => toast(e.message, true)) }, dl ? `${pct} %` : 'Télécharger'),
          x.installed && x.name !== m.active && h('button', { class: 'btn primary', onclick: () => saveSetting('general.model', x.name).then(draw) }, 'Utiliser'),
          x.installed && x.name !== m.active && h('button', { class: 'btn', onclick: e => {
            // confirmation en deux temps, dans la page (pas de boîte de dialogue JavaScript)
            const b = e.currentTarget;
            if (b.dataset.armed) { post('api/models/delete', { name: x.name }).then(draw).catch(err => toast(err.message, true)); return; }
            b.dataset.armed = '1'; b.textContent = `Confirmer (${mb(x.size_mb)})`; b.classList.add('danger');
            setTimeout(() => { if (b.isConnected) { delete b.dataset.armed; b.textContent = 'Supprimer'; b.classList.remove('danger'); } }, 4000);
          } }, 'Supprimer'),
        ]),
        dl && h('div', { class: 'prog' }, h('i', { style: `width:${pct}%` })));
    };
    const dz = m.diarization;
    set(main, h('div', { class: 'page-h' }, h('div', {}, h('h1', {}, 'Modèles'),
      h('p', { class: 'sub' }, 'Modèles de reconnaissance Whisper, téléchargés une fois puis utilisés hors ligne. Empreinte SHA-256 vérifiée.'))),
      h('div', { id: 'restart' }),
      h('div', { class: 'group-t' }, 'Reconnaissance vocale'),
      h('div', { class: 'group' }, m.models.map(x => row(x))),
      h('div', { class: 'group-t' }, 'Séparation des voix'),
      h('div', { class: 'group' }, row({ name: 'diarisation', label: 'Modèles de diarisation', desc: 'Qui parle ? pyannote + empreintes vocales', size_mb: dz.size_mb, installed: dz.installed, download: dz.download },
        (x, dl) => x.installed ? h('span', { class: 'tagx ok' }, 'Installés') : h('button', { class: 'btn', disabled: dl, onclick: () => post('api/models/download', { name: 'diarisation' }).then(draw) },
          dl ? `${Math.round((x.download.got / (x.download.total || 1)) * 100)} %` : 'Télécharger'))));
    showRestart();
    return busy;
  };
  const loop = async () => { const busy = await draw(); if (busy && my === seq) setTimeout(loop, 700); };
  await loop();
}

// --- autorisations -----------------------------------------------------------------------

function permRows(s, compact) {
  const st = (ok, warnLabel = 'À autoriser') => h('span', { class: 'pill ' + (ok ? 'ok' : 'warn') }, ok ? 'Autorisé' : warnLabel);
  const micOk = s.mic === 'granted';
  return [
    srow('Micro', 'Pour entendre votre voix. Rien ne quitte ce Mac.', [st(micOk, s.mic === 'denied' ? 'Refusé' : 'À autoriser'),
      !micOk && h('button', { class: 'btn primary', onclick: () => native('perm', { what: 'mic' }) }, s.mic === 'denied' ? 'Ouvrir les réglages' : 'Autoriser')]),
    srow('Accessibilité', 'Pour la touche de dictée et l\'insertion du texte au curseur. vocscript se relance une fois l\'autorisation donnée.', [st(s.ax),
      !s.ax && h('button', { class: 'btn primary', onclick: () => native('perm', { what: 'ax' }) }, 'Autoriser')]),
    s.globe.uses_fn && srow('Touche Globe (Fn)', `Réglages Système > Clavier > « Appuyer sur la touche Globe pour » : Ne rien faire. Actuellement : ${s.globe.label}.`,
      [h('span', { class: 'pill ' + (s.globe.ok ? 'ok' : 'warn') }, s.globe.ok ? 'Prête' : 'À régler'),
        !s.globe.ok && h('button', { class: 'btn', onclick: () => native('perm', { what: 'keyboard' }) }, 'Ouvrir Clavier')]),
    !compact && srow('Surveillance de l\'entrée', 'Seulement si la touche ne répond pas malgré l\'Accessibilité.', [st(s.input, 'Non accordée'),
      !s.input && h('button', { class: 'btn', onclick: () => native('perm', { what: 'input' }) }, 'Autoriser')]),
  ];
}
async function viewPermissions(my) {
  if (!SYS) { native('state'); await new Promise(r => { sysWaiters.push(r); setTimeout(r, 1500); }); }
  if (my !== seq) return;
  const box = h('div', { class: 'group' });
  const draw = s => set(box, permRows(s));
  set(main, h('div', { class: 'page-h' }, h('div', {}, h('h1', {}, 'Autorisations'), h('p', { class: 'sub' }, 'Ce dont vocscript a besoin pour dicter dans toutes vos apps.'))),
    relaunchBanner(SYS),
    box);
  if (SYS) draw(SYS); else set(box, h('div', { class: 'empty' }, 'État indisponible hors de l\'application.'));
  onSys = draw;
}

// --- à propos -----------------------------------------------------------------------------

const PROJECT_URL = 'https://github.com/MahafalyRandriamiarisoa/vocscript';
async function viewAbout(my, arg) {
  if (!SYS && NATIVE) { native('state'); await new Promise(r => { sysWaiters.push(r); setTimeout(r, 800); }); }
  if (my !== seq) return;
  const upd = h('div', { class: 'muted small' });
  const wait = h('div');
  const offer = (latest, current) => h('div', { class: 'banner' }, h('div', { class: 'grow' }, `Version ${latest} disponible (vous avez ${current}).`),
    h('button', { class: 'btn primary', onclick: e => { e.target.disabled = true; e.target.textContent = 'Installation…'; post('api/update/install', {}).then(() => { set(upd, null); toast('Mise à jour installée : relance…'); native('relaunch', { page: 'apropos' }); }).catch(x => { toast(x.message, true); e.target.disabled = false; e.target.textContent = 'Installer'; }); } }, 'Installer'));
  const check = async () => {
    set(upd, 'Recherche…');
    try {
      const r = await post('api/update/check', {});
      set(upd, r.installed ? `Version ${r.installed} installée : elle s'ouvrira à la relance de vocscript.`
        : r.newer ? offer(r.latest, r.current) : `vocscript est à jour (${r.current}).`);
    } catch (e) { set(upd, failed(e)); }
  };
  set(main, h('div', { class: 'about' },
    h('img', { src: document.getElementById('logo').getAttribute('src'), alt: '' }),
    h('h1', {}, 'vocscript'),
    h('p', { class: 'ver' }, `Version ${SYS?.version || META.version || ''} · dictée et transcription 100 % locales`),
    h('div', { class: 'row' },
      h('button', { class: 'btn', onclick: check }, 'Rechercher les mises à jour'),
      h('a', { class: 'btn', href: PROJECT_URL }, 'Page du projet')),
    upd, wait,
    h('p', { class: 'muted small', style: 'margin-top:24px' }, 'Logiciel libre sous licence MIT. Reconnaissance : whisper.cpp. Aucune donnée ne quitte ce Mac.')));
  if (arg === 'maj') check();
  // version trouvée par la recherche quotidienne : proposée sans nouvelle requête
  else if (SYS?.update_available && !SYS.update_installed) set(upd, offer(SYS.update_available, SYS.version));
  const drawWait = st => set(wait, relaunchBanner(st));
  if (SYS) drawWait(SYS);
  onSys = drawWait;
}

// --- assistant de premier lancement -------------------------------------------------------

let wizStep = 0;
async function viewWelcome(my, arg) {
  document.body.classList.add('focus');
  if (arg !== undefined && !Number.isNaN(Number(arg))) wizStep = Number(arg);
  if (!SYS && NATIVE) { native('state'); await new Promise(r => { sysWaiters.push(r); setTimeout(r, 1500); }); }
  if (my !== seq) return;
  const steps = ['bienvenue', 'modele', 'autorisations', 'essai', 'fin'];
  const go = n => { wizStep = n; location.hash = `bienvenue/${n}`; };
  const frame = (body, acts) => h('div', { class: 'wiz' },
    h('div', { class: 'steps' }, steps.map((_, i) => h('i', { class: i <= wizStep ? 'on' : '' }))),
    h('div', { class: 'card' }, body, h('div', { class: 'acts' }, acts)));
  const logo = document.getElementById('logo').getAttribute('src');
  const s = steps[wizStep] || 'bienvenue';
  onSys = null; onDictated = null;
  if (s === 'bienvenue') {
    set(main, h('div', { class: 'wiz' }, h('div', { class: 'hero' }, h('img', { src: logo, alt: '' }), h('h1', {}, 'Bienvenue dans vocscript'),
      h('p', {}, 'Dictez dans toutes vos apps et transcrivez vos réunions. Tout reste sur ce Mac.')),
      h('div', { class: 'card' },
        h('p', { class: 'lead', style: 'margin:0' }, 'Trois minutes pour tout préparer : choisir le modèle de reconnaissance, autoriser le micro et l\'accès au clavier, puis un essai.'),
        h('div', { class: 'acts' }, h('span'), h('button', { class: 'btn primary big', onclick: () => go(1) }, 'Commencer')))));
  } else if (s === 'modele') {
    const m = await api('api/models');
    if (my !== seq) return;
    let choice = m.models.find(x => x.installed && x.name === m.active)?.name || m.recommended;
    const box = h('div');
    const drawOpts = () => set(box, m.models.filter(x => ['large-v3-turbo-q5_0', 'small-q5_1', 'large-v3-turbo-q8_0'].includes(x.name)).map(x => {
      const r = h('input', { type: 'radio', name: 'm' });
      r.checked = x.name === choice;
      return h('label', { class: 'opt' + (x.name === choice ? ' on' : ''), onclick: () => { choice = x.name; drawOpts(); } }, r,
        h('div', {}, h('b', {}, x.name === 'large-v3-turbo-q5_0' ? 'Précis et rapide' : x.name === 'small-q5_1' ? 'Léger' : 'Le plus précis'),
          ' ', x.name === m.recommended && h('span', { class: 'tagx acc' }, 'Conseillé pour ce Mac'), x.installed && h('span', { class: 'tagx ok' }, 'Installé'),
          h('div', { class: 'muted small' }, `${x.desc} · ${mb(x.size_mb)}`)));
    }));
    drawOpts();
    const status = h('div');
    const btn = h('button', { class: 'btn primary big' }, 'Télécharger et continuer');
    btn.onclick = async () => {
      btn.disabled = true;
      try {
        await saveSettingQuiet('general.model', choice);
        const mm = await api('api/models');
        if (!mm.models.find(x => x.name === choice)?.installed) await post('api/models/download', { name: choice });
        const poll = async () => {
          const x = (await api('api/models')).models.find(y => y.name === choice);
          if (my !== seq) return;
          if (x.installed) { go(2); return; }
          const d = x.download;
          if (d?.error) { set(status, h('div', { class: 'note warn' }, d.error)); btn.disabled = false; return; }
          const pct = d && d.total ? Math.round(d.got / d.total * 100) : 0;
          set(status, h('div', { class: 'prog', style: 'margin-top:14px' }, h('i', { style: `width:${pct}%` })),
            h('p', { class: 'muted small' }, d && d.total ? `${mb(Math.round(d.got / 1e6))} sur ${mb(Math.round(d.total / 1e6))}` : 'Connexion…'));
          setTimeout(poll, 600);
        };
        poll();
      } catch (e) { set(status, failed(e)); btn.disabled = false; }
    };
    set(main, frame([h('h2', {}, 'Modèle de reconnaissance'),
      h('p', { class: 'lead' }, 'Téléchargé une seule fois depuis Hugging Face, puis tout fonctionne hors ligne.'), box, status],
      [h('button', { class: 'link', onclick: () => go(0) }, 'Retour'), btn]));
  } else if (s === 'autorisations') {
    const box = h('div', { class: 'group', style: 'margin:0' });
    const next = h('button', { class: 'btn primary big', onclick: () => go(3) }, 'Continuer');
    const draw = st => { set(box, permRows(st, true)); next.textContent = (st.mic === 'granted' && st.ax) ? 'Continuer' : 'Continuer quand même'; };
    set(main, frame([h('h2', {}, 'Autorisations'),
      h('p', { class: 'lead' }, 'macOS demande votre accord pour le micro et pour l\'accès au clavier. Après l\'Accessibilité, vocscript se relance tout seul et revient ici.'), box],
      [h('button', { class: 'link', onclick: () => go(1) }, 'Retour'), next]));
    if (SYS) draw(SYS);
    onSys = draw;
  } else if (s === 'essai') {
    const out = h('textarea', { placeholder: 'Cliquez ici, puis maintenez la touche et parlez…' });
    const key = SYS?.trigger || 'Fn';
    const wait = h('div', { class: 'muted small', style: 'margin-top:8px' });
    const showReady = st => set(wait, st.ready ? 'Modèle prêt.' : 'Chargement du modèle…');
    if (SYS) showReady(SYS);
    onSys = showReady;
    onDictated = t => { if (!out.value.includes(t)) out.value = (out.value + ' ' + t).trim(); toast('Dictée reçue'); };
    set(main, frame([h('h2', {}, 'Essai'),
      h('p', { class: 'lead' }, 'Cliquez dans le champ, maintenez ', h('kbd', { class: 'k' }, key), ' et dites une phrase, puis relâchez. Double appui : mains libres, un nouvel appui pour finir.'),
      out, wait],
      [h('button', { class: 'link', onclick: () => go(2) }, 'Retour'), h('button', { class: 'btn primary big', onclick: () => go(4) }, 'Continuer')]));
    setTimeout(() => out.focus(), 50);
  } else {
    const key = SYS?.trigger || 'Fn';
    set(main, frame([h('h2', {}, 'C\'est prêt'),
      h('div', { class: 'group', style: 'margin:12px 0' },
        srow('Dicter', 'Dans n\'importe quelle app, au curseur.', h('span', {}, h('kbd', { class: 'k' }, key), ' maintenue')),
        srow('Mains libres', 'Un nouvel appui pour finir, Échap pour annuler.', h('span', {}, 'double ', h('kbd', { class: 'k' }, key))),
        srow('Enregistrer une réunion', 'Transcription et compte rendu à la fin.', h('span', {}, h('kbd', { class: 'k' }, key), ' + ', h('kbd', { class: 'k' }, 'Espace'))),
        srow('Lancer vocscript à l\'ouverture de session', null, sw('login', SYS?.login, on => native('login', { on })))),
      h('p', { class: 'muted small' }, 'vocscript vit dans la barre des menus. Réglages et historique : menu « Ouvrir vocscript ».')],
      [h('button', { class: 'link', onclick: () => go(3) }, 'Retour'),
        h('button', { class: 'btn primary big', onclick: () => { native('setup_done'); document.body.classList.remove('focus'); location.hash = 'vue'; } }, 'Terminer')]));
  }
}
async function saveSettingQuiet(key, value) {
  await post('api/settings', { changes: { [key]: value } });
}

// --- navigation ------------------------------------------------------------------

const routes = {
  vue: viewOverview, ecoute: viewPassive, transcripts: viewTranscripts, lecture: viewLecture, dictees: viewDictations, mots: viewWords,
  reglages: viewSettings, modeles: viewModels, autorisations: viewPermissions, apropos: viewAbout, bienvenue: viewWelcome,
};
const STAT_PAGES = new Set(['vue', 'ecoute']);

async function route() {
  const [name, ...rest] = (location.hash.slice(1) || 'vue').split('/');
  const known = routes[name] && (META.app || !['reglages', 'modeles', 'autorisations', 'apropos', 'bienvenue'].includes(name));
  const view = known ? routes[name] : viewOverview;
  const arg = rest.length ? decodeURIComponent(rest.join('/')) : undefined;
  if (name !== 'bienvenue') document.body.classList.remove('focus');
  native('route', { page: location.hash.slice(1) });
  onSys = null; onDictated = null;
  const tab = name === 'lecture' ? 'transcripts' : name === 'reglages' ? `reglages/${arg || 'general'}` : known ? name : 'vue';
  fitHeader();
  for (const a of document.querySelectorAll('#nav a')) a.classList.toggle('on', a.dataset.k === tab);
  document.getElementById('range').style.visibility = STAT_PAGES.has(name) || !known ? 'visible' : 'hidden';
  const my = ++seq;
  // même onglet transcripts : on garde la liste et sa position de défilement
  const keep = name === 'transcripts' && main.querySelector('.split .list');
  const scroll = keep ? keep.scrollTop : 0;
  if (!keep) set(main, loading());
  try {
    await view(my, name === 'transcripts' && arg ? Number(arg) : arg);
    const l = main.querySelector('.split .list');
    if (keep && l) l.scrollTop = scroll;
  } catch (e) { if (my === seq) set(main, failed(e)); }
}

for (const b of document.querySelectorAll('#range button')) {
  b.classList.toggle('on', Number(b.dataset.d) === days);
  b.addEventListener('click', () => {
    days = Number(b.dataset.d);
    sessionStorage.setItem('days', days);
    for (const x of document.querySelectorAll('#range button')) x.classList.toggle('on', x === b);
    route();
  });
}
window.addEventListener('hashchange', route);
new ResizeObserver(fitHeader).observe(document.querySelector('.topbar'));
window.addEventListener('resize', fitHeader);
(async () => {
  try { META = await api('api/meta'); } catch (e) { /* pied de page par défaut */ }
  buildNav();
  const foot = document.getElementById('foot');
  foot.textContent = 'Tout reste sur ce Mac';
  if (NATIVE) native('state');
  route();
})();
