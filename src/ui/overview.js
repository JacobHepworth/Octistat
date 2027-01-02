(() => {
  const get = id => document.getElementById(id);
  const home = get('home-panels');
  if (!home) return;
  // The user page's layout is saved on the server and shared. Only administrators can edit it.
  const trigger = get('customize');
  const saveUrl = home.dataset.saveUrl;
  const dialog = get('home-settings');
  const storageKey = 'octistat.overview.v1';
  const widgets = new Map([...home.children].map(node => [node.dataset.widget, node]));
  const metrics = [...home.querySelectorAll('[data-metric]')];
  const fields = saveUrl ? {} : {
    client: 'Server and client', video: 'Video and speed', audio: 'Audio',
    times: 'Playback times', trends: 'Metric sparklines'
  };
  const all = {
    order: [...widgets.keys()], sections: [...widgets.keys()],
    metrics: metrics.map(node => node.dataset.metric), fields: Object.keys(fields),
    // The left section of each side-by-side pair. The next section in order is its partner.
    pairs: []
  };
  const defaults = {
    ...all, metrics: all.metrics.slice(0, 8), fields: saveUrl ? [] : ['client', 'times', 'trends']
  };
  const compact = {
    order: all.order,
    sections: home.dataset.compact?.split(' ') || ['live','summary','daily','preferences','viewers'],
    metrics: all.metrics.slice(0, 4), fields: [], pairs: []
  };

  function valid(layout) {
    return layout && Object.keys(all).every(key =>
      Array.isArray(layout[key]) && layout[key].every(id => (key === 'pairs' ? all.order : all[key]).includes(id))
      && new Set(layout[key]).size === layout[key].length
    ) && layout.order.length === all.order.length && layout.sections.length > 0
      && (!layout.sections.includes('summary') || layout.metrics.length > 0)
      && rowsOf(layout).filter(row => row.length === 2).length === layout.pairs.length;
  }

  function rowsOf({ order, pairs }) {
    const rows = [];
    for (let i = 0; i < order.length; i++) {
      rows.push(pairs.includes(order[i]) && i + 1 < order.length ? [order[i], order[++i]] : [order[i]]);
    }
    return rows;
  }

  function apply(layout) {
    const panels = layout.order.map(id => widgets.get(id));
    const shown = [...home.children].filter(node => node.dataset.widget);
    // Moving a panel drops focus inside it, so only move them when the order changes.
    if (panels.some((panel, index) => panel !== shown[index])) home.append(...panels);
    for (const row of rowsOf(layout)) {
      const visible = row.filter(id => layout.sections.includes(id));
      for (const id of row) {
        widgets.get(id).hidden = !visible.includes(id);
        // A section takes the full width when its partner is hidden.
        widgets.get(id).classList.toggle('half', visible.length === 2);
      }
    }
    for (const node of metrics) node.hidden = !layout.metrics.includes(node.dataset.metric);
    home.querySelectorAll('[data-field]').forEach(node => {
      node.hidden = !layout.fields.includes(node.dataset.field);
    });
    home.querySelectorAll('.stream-info').forEach(node => {
      node.hidden = !node.querySelector('[data-field]:not([hidden])');
    });
  }

  let current = defaults;
  try {
    const saved = saveUrl
      ? { ...JSON.parse(home.dataset.layout), metrics: [], fields: [] }
      : JSON.parse(localStorage.getItem(storageKey));
    // Show sections added since this layout was saved, next to their default neighbor.
    if (Array.isArray(saved?.order) && Array.isArray(saved.sections)) {
      if (!Array.isArray(saved.pairs)) saved.pairs = [];
      all.order.forEach((id, index) => {
        if (saved.order.includes(id)) return;
        const before = all.order[index - 1];
        // Never split a pair.
        saved.order.splice(saved.order.indexOf(before) + (saved.pairs.includes(before) ? 2 : 1), 0, id);
        saved.sections.push(id);
      });
    }
    if (valid(saved)) current = saved;
  } catch { /* Storage can be disabled or contain invalid JSON. */ }
  apply(current);
  document.addEventListener('octistat:live', () => {
    for (const node of home.children) {
      if (node.dataset.widget) widgets.set(node.dataset.widget, node);
    }
    apply(current);
  });

  if (!trigger) return;
  trigger.hidden = false;

  function option(id, name, selected) {
    const label = document.createElement('label');
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.value = id;
    input.checked = selected.includes(id);
    label.append(input, name);
    return label;
  }

  function populate(layout) {
    landing?.();
    get('settings-error').textContent = '';
    get('metric-options')?.replaceChildren(...metrics.map(node =>
      option(node.dataset.metric, node.querySelector('dt').textContent, layout.metrics)));
    get('field-options')?.replaceChildren(...Object.entries(fields).map(([id, name]) =>
      option(id, name, layout.fields)));
    get('section-status').textContent = '';
    const cards = new Map(layout.order.map(id => [id, sectionCard(id, layout.sections)]));
    list.replaceChildren(...rowsOf(layout).map(ids => sectionRow(...ids.map(id => cards.get(id)))));
  }

  // Section cards: each row holds one full-width card or two side by side.
  const list = get('section-options');
  const cardName = card => card.querySelector('label').textContent;

  function sectionRow(...cards) {
    const row = document.createElement('div');
    row.className = 'card-row';
    row.append(...cards);
    return row;
  }

  function sectionCard(id, selected) {
    const panel = widgets.get(id);
    const name = panel.dataset.name || panel.querySelector('h2').textContent;
    const card = document.createElement('div');
    card.className = 'section-card';
    const handle = document.createElement('button');
    handle.type = 'button';
    handle.className = 'card-handle';
    handle.textContent = '⠿';
    handle.setAttribute('aria-label', 'Move ' + name);
    handle.setAttribute('aria-describedby', 'section-help');
    handle.onkeydown = event => moveByKey(event, card);
    card.append(handle, option(id, name, selected));
    return card;
  }

  // Runs a layout change and slides every card from where it was to where it lands.
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const glide = { duration: 200, easing: 'cubic-bezier(.2,.7,.2,1)' };

  function slide(change) {
    // The landing spot jumps straight into place. The copy under the pointer shows the movement.
    const cards = [...list.querySelectorAll('.section-card:not(.landing)')];
    // Measured mid-animation, so an interrupted slide carries on from where it is.
    const before = new Map(cards.map(card => [card, card.getBoundingClientRect()]));
    for (const card of cards) card.getAnimations().forEach(animation => animation.cancel());
    change();
    if (still.matches) return;
    const after = cards.map(card => [card, card.getBoundingClientRect()]);
    for (const [card, to] of after) {
      const from = before.get(card);
      const dx = from.left - to.left;
      const dy = from.top - to.top;
      if (Math.abs(dx) + Math.abs(dy) + Math.abs(from.width - to.width) < 1) continue;
      card.animate([
        { transform: `translate(${dx}px,${dy}px)`, width: from.width + 'px' },
        { transform: 'none', width: to.width + 'px' }
      ], glide);
    }
  }

  function announce(card) {
    const other = card.previousElementSibling || card.nextElementSibling;
    get('section-status').textContent = cardName(card) + (other
      ? ' is beside ' + cardName(other) + '.'
      : ' is full width in row ' + ([...list.children].indexOf(card.parentElement) + 1) + '.');
  }

  function place(card, move) {
    slide(() => {
      const from = card.parentElement;
      move(from);
      if (!from.children.length) from.remove();
    });
    announce(card);
  }

  function moveByKey(event, card) {
    const step = { ArrowUp: -1, ArrowDown: 1, ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (!step) return;
    event.preventDefault();
    if (drag) return;
    landing?.();
    const row = card.parentElement;
    const paired = row.children.length === 2;
    const put = (target, node) => step < 0 ? target.before(node) : target.after(node);
    if (event.key === 'ArrowUp' || event.key === 'ArrowDown') {
      const target = paired ? row : step < 0 ? row.previousElementSibling : row.nextElementSibling;
      if (target) place(card, () => put(target, sectionRow(card)));
    } else {
      const target = paired ? row
        : [row.previousElementSibling, row.nextElementSibling].find(near => near?.children.length === 1);
      if (target) place(card, () => step < 0 ? target.prepend(card) : target.append(card));
    }
    event.currentTarget.focus();
    card.scrollIntoView({ block: 'nearest' });
  }

  // While dragging, a copy of the card follows the pointer and the card itself marks where it
  // will land. `rows` holds the other cards. `gap` is the index of one empty row, kept open even
  // when the card sits beside another, so rows never shift under the pointer.
  let drag = null;
  let landing = null;
  const body = dialog.querySelector('.settings-body');
  const pairDelay = 140;
  const sameSpot = (a, b) => a.type === b.type && a.row === b.row && a.side === b.side;

  function arrange({ card, rows, gap, spot, home, height }, done) {
    const next = rows.map(row => [...row]);
    const beside = (row, side, node) => side ? next[row].push(node) : next[row].unshift(node);
    let open = [];
    if (spot.type === 'gap') open = [card];
    else if (spot.type === 'beside') beside(spot.row, spot.side, card);
    else {
      // A full row: the card it replaces moves to the open space.
      const [pushed] = next[spot.row].splice(spot.side, 1, card);
      if (gap === null) beside(home.row, home.side, pushed);
      else open = [pushed];
    }
    const elements = next.map(cards => sectionRow(...cards));
    if (gap !== null && (open.length || !done)) {
      const row = sectionRow(...open);
      if (!done) row.style.minHeight = height + 'px';
      if (!open.length) row.classList.add('open-row');
      elements.splice(gap, 0, row);
    }
    list.replaceChildren(...elements);
  }

  // Returns the spot under the pointer, and the gap position it needs.
  function findSpot() {
    const { rows, gap, spot, x } = drag;
    const top = list.getBoundingClientRect().top;
    const y = drag.y - top;
    const elements = [...list.children];
    const base = list.offsetTop;
    let index = 0;
    let distance = Infinity;
    elements.forEach((element, i) => {
      const start = element.offsetTop - base;
      const away = Math.max(start - y, y - start - element.offsetHeight, 0);
      if (away < distance) { index = i; distance = away; }
    });
    if (index === gap) return { spot: { type: 'gap' }, gap };
    const row = gap !== null && index > gap ? index - 1 : index;
    const element = elements[index];
    const height = (y - (element.offsetTop - base)) / element.offsetHeight;
    // Leaving a pair takes a clearer move than joining one.
    const edge = spot.row === row ? .1 : .25;
    if (height < edge || height > 1 - edge) {
      const at = row + (height > .5 ? 1 : 0);
      return { spot: { type: 'gap' }, gap: at };
    }
    const box = element.getBoundingClientRect();
    const middle = box.left + box.width / 2;
    let side = x > middle ? 1 : 0;
    // Near the middle, keep the current side so it doesn't flicker.
    if (spot.row === row && Math.abs(x - middle) < 16) side = spot.side;
    return { spot: { type: rows[row].length === 2 ? 'swap' : 'beside', row, side }, gap };
  }

  function settle() {
    clearTimeout(drag.timer);
    drag.timer = 0;
    const next = findSpot();
    if (sameSpot(next.spot, drag.spot) && next.gap === drag.gap) return;
    slide(() => {
      Object.assign(drag, next);
      arrange(drag);
    });
    fitCopy();
  }

  // The copy takes the size of its landing spot and stays under the pointer as it resizes.
  function fitCopy() {
    const width = drag.card.offsetWidth;
    drag.copy.style.width = width + 'px';
    drag.copy.style.marginLeft = -drag.grabX * width + 'px';
  }

  function trackDrag() {
    drag.copy.style.transform = `translate(${drag.x}px,${drag.y - drag.grabY}px)`;
    const { spot, gap } = findSpot();
    if (sameSpot(spot, drag.spot) && gap === drag.gap) {
      clearTimeout(drag.timer);
      drag.timer = 0;
    } else if (spot.type === 'gap' || spot.row === drag.spot.row) {
      settle();
    } else if (!drag.timer) {
      // Wait a moment before pairing, so cards don't shrink as the pointer passes over them.
      drag.timer = setTimeout(settle, pairDelay);
    }
  }

  function startDrag() {
    const { card } = drag;
    const box = card.getBoundingClientRect();
    const all = [...list.children];
    const index = all.indexOf(card.parentElement);
    const side = [...card.parentElement.children].indexOf(card);
    const alone = card.parentElement.children.length === 1;
    const rows = all.map(row => [...row.children].filter(node => node !== card)).filter(row => row.length);
    const copy = card.cloneNode(true);
    copy.classList.add('card-copy');
    copy.inert = true;
    Object.assign(drag, {
      active: true, copy, rows, height: box.height, timer: 0,
      focused: card.contains(document.activeElement),
      grabX: (drag.startX - box.left) / box.width, grabY: drag.startY - box.top,
      gap: alone ? index : null,
      spot: alone ? { type: 'gap' } : { type: 'beside', row: index, side },
      home: { row: index, side }
    });
    drag.origin = { rows, gap: drag.gap, spot: drag.spot, home: drag.home };
    card.classList.add('landing');
    body.append(copy);
    fitCopy();
    // The cards move in the page while dragging, so the list holds the pointer.
    list.setPointerCapture(drag.id);
    requestAnimationFrame(autoScroll);
  }

  function autoScroll() {
    if (!drag?.active) return;
    const box = body.getBoundingClientRect();
    const edge = 56;
    const depth = drag.y < box.top + edge ? drag.y - box.top - edge
      : drag.y > box.bottom - edge ? drag.y - box.bottom + edge : 0;
    if (depth) {
      const from = body.scrollTop;
      body.scrollTop += Math.sign(depth) * Math.ceil(Math.min(Math.abs(depth) / edge, 1) * 12);
      if (body.scrollTop !== from) trackDrag();
    }
    requestAnimationFrame(autoScroll);
  }

  function endDrag(drop) {
    if (!drag) return;
    if (!drag.active) { drag = null; return; }
    if (drop) settle();
    else Object.assign(drag, drag.origin);
    const { card, copy, timer, focused } = drag;
    clearTimeout(timer);
    const from = copy.getBoundingClientRect();
    slide(() => arrange(drag, true));
    drag = null;
    // The browser may still send a click for this drag. Do not toggle the checkbox.
    const stop = event => { event.preventDefault(); event.stopPropagation(); };
    list.addEventListener('click', stop, { capture: true, once: true });
    setTimeout(() => list.removeEventListener('click', stop, true));
    if (focused) card.querySelector('.card-handle').focus({ preventScroll: true });
    if (drop) announce(card);

    // Glide the copy into its spot, then show the real card there.
    const to = card.getBoundingClientRect();
    landing = () => {
      landing = null;
      copy.remove();
      card.classList.remove('landing');
    };
    if (still.matches) return landing();
    copy.classList.add('dropped');
    copy.style.marginLeft = 0;
    copy.animate([
      { transform: `translate(${from.left}px,${from.top}px)`, width: from.width + 'px' },
      { transform: `translate(${to.left}px,${to.top}px)`, width: to.width + 'px' }
    ], { ...glide, fill: 'forwards' });
    const finish = landing;
    setTimeout(() => { if (landing === finish) finish(); }, glide.duration);
  }

  list.onpointerdown = event => {
    const card = event.target.closest('.section-card');
    if (!card || drag || event.button !== 0) return;
    landing?.();
    drag = {
      card, id: event.pointerId, x: event.clientX, y: event.clientY,
      startX: event.clientX, startY: event.clientY
    };
  };
  dialog.addEventListener('pointermove', event => {
    if (event.pointerId !== drag?.id) return;
    drag.x = event.clientX;
    drag.y = event.clientY;
    if (!drag.active) {
      if (Math.hypot(drag.x - drag.startX, drag.y - drag.startY) < 6) return;
      startDrag();
    }
    trackDrag();
  });
  window.addEventListener('pointerup', event => { if (event.pointerId === drag?.id) endDrag(true); });
  window.addEventListener('pointercancel', event => { if (event.pointerId === drag?.id) endDrag(false); });
  // Escape cancels a drag before it closes the dialog.
  dialog.addEventListener('cancel', event => {
    if (drag?.active) event.preventDefault();
    endDrag(false);
  });

  trigger.onclick = () => {
    populate(current);
    dialog.showModal();
    dialog.querySelector('.settings-body').scrollTop = 0;
  };
  get('close-settings').onclick = () => dialog.close();
  get('defaults').onclick = () => populate(defaults);
  get('compact').onclick = () => populate(compact);
  get('show-all').onclick = () => populate(all);
  const values = selector => [...dialog.querySelectorAll(selector)].map(input => input.value);
  dialog.querySelector('form').onsubmit = async event => {
    event.preventDefault();
    const next = {
      order: values('#section-options input'), sections: values('#section-options :checked'),
      metrics: values('#metric-options :checked'), fields: values('#field-options :checked'),
      pairs: [...list.children].filter(row => row.children.length === 2)
        .map(row => row.querySelector('input').value)
    };
    if (!valid(next)) {
      get('settings-error').textContent = next.sections.length
        ? 'Choose a metric or hide Activity.' : 'Choose at least one section.';
      return;
    }
    if (saveUrl) {
      const save = event.submitter || dialog.querySelector('.btn-primary');
      save.disabled = true;
      const { order, sections, pairs } = next;
      const saved = await fetch(saveUrl, {
        method: 'POST', credentials: 'same-origin',
        body: new URLSearchParams({ layout: JSON.stringify({ order, sections, pairs }) })
      }).then(response => response.ok && !response.redirected, () => false);
      save.disabled = false;
      if (!saved) {
        get('settings-error').textContent = 'The layout could not be saved. Try again.';
        return;
      }
    }
    current = next;
    apply(current);
    dialog.close();
    const status = get('settings-status');
    status.hidden = true;
    if (saveUrl) return;
    try {
      localStorage.setItem(storageKey, JSON.stringify(current));
    } catch {
      status.textContent = 'Layout applied for this page only. Browser storage is unavailable.';
      status.hidden = false;
    }
  };
})();
