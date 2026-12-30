(() => {
  const get = id => document.getElementById(id);
  const trigger = get('customize');
  if (!trigger) return;

  const home = get('home-panels');
  const dialog = get('home-settings');
  const storageKey = 'octistat.overview.v1';
  const widgets = new Map([...home.children].map(node => [node.dataset.widget, node]));
  const metrics = [...home.querySelectorAll('[data-metric]')];
  const fields = {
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
    ...all, metrics: all.metrics.slice(0, 8), fields: ['client', 'times', 'trends']
  };
  const compact = {
    order: all.order, sections: ['live','summary','daily','preferences','viewers'],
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
    const saved = JSON.parse(localStorage.getItem(storageKey));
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
  trigger.hidden = false;
  document.addEventListener('octistat:live', () => {
    for (const node of home.children) {
      if (node.dataset.widget) widgets.set(node.dataset.widget, node);
    }
    apply(current);
  });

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
    get('settings-error').textContent = '';
    get('metric-options').replaceChildren(...metrics.map(node =>
      option(node.dataset.metric, node.querySelector('dt').textContent, layout.metrics)));
    get('field-options').replaceChildren(...Object.entries(fields).map(([id, name]) =>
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

  // Every move goes through here so emptied rows are removed and the result is announced.
  function place(card, move) {
    const from = card.parentElement;
    move(from);
    if (!from.children.length) from.remove();
    const other = card.previousElementSibling || card.nextElementSibling;
    get('section-status').textContent = cardName(card) + (other
      ? ' is beside ' + cardName(other) + '.'
      : ' is full width in row ' + ([...list.children].indexOf(card.parentElement) + 1) + '.');
  }

  function moveByKey(event, card) {
    const step = { ArrowUp: -1, ArrowDown: 1, ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (!step) return;
    event.preventDefault();
    if (drag) return;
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
  }

  let drag = null;
  const body = dialog.querySelector('.settings-body');

  function dropTarget(x, y) {
    let row = null;
    let distance = Infinity;
    for (const candidate of list.children) {
      const box = candidate.getBoundingClientRect();
      const gap = Math.max(box.top - y, y - box.bottom, 0);
      if (gap < distance) { row = candidate; distance = gap; }
    }
    const others = [...row.children].filter(card => card !== drag.card);
    if (!others.length) return null;
    const box = row.getBoundingClientRect();
    const height = (y - box.top) / box.height;
    if (height < .25) return { node: row, side: 'before' };
    if (height > .75) return { node: row, side: 'after' };
    const right = x > box.left + box.width / 2;
    if (others.length === 2) return { node: others[right ? 1 : 0], side: 'swap' };
    return { node: others[0], side: right ? 'right' : 'left' };
  }

  function trackDrag() {
    const { card, x, y, startX, startY, startScroll } = drag;
    const row = card.parentElement.getBoundingClientRect();
    const area = list.getBoundingClientRect();
    // Keep the card inside the list so dragging never grows the scroll area.
    const clamp = (value, low, high) => Math.min(Math.max(value, low), high);
    const left = row.left + card.offsetLeft - card.parentElement.offsetLeft;
    const dx = clamp(x - startX, area.left - left, area.right - left - card.offsetWidth);
    const dy = clamp(y - startY + body.scrollTop - startScroll,
      area.top - row.top, area.bottom - row.top - card.offsetHeight);
    card.style.transform = `translate(${dx}px,${dy}px)`;
    drag.target?.node.removeAttribute('data-drop');
    drag.target = dropTarget(x, y);
    if (drag.target) drag.target.node.dataset.drop = drag.target.side;
  }

  function autoScroll() {
    if (!drag?.active) return;
    const box = body.getBoundingClientRect();
    const speed = drag.y < box.top + 40 ? -8 : drag.y > box.bottom - 40 ? 8 : 0;
    if (speed) {
      body.scrollTop += speed;
      trackDrag();
    }
    requestAnimationFrame(autoScroll);
  }

  function endDrag(drop) {
    if (!drag) return;
    const { card, target, active } = drag;
    drag = null;
    if (!active) return;
    card.classList.remove('dragging');
    card.style.transform = '';
    target?.node.removeAttribute('data-drop');
    // The browser may still send a click for this drag. Do not toggle the checkbox.
    const stop = event => { event.preventDefault(); event.stopPropagation(); };
    list.addEventListener('click', stop, { capture: true, once: true });
    setTimeout(() => list.removeEventListener('click', stop, true));
    if (!drop || !target) return;
    const { node, side } = target;
    place(card, from => {
      if (side === 'before') node.before(sectionRow(card));
      else if (side === 'after') node.after(sectionRow(card));
      else if (side === 'left') node.before(card);
      else if (side === 'right') node.after(card);
      else {
        const spot = document.createComment('');
        card.replaceWith(spot);
        node.replaceWith(card);
        spot.replaceWith(node);
      }
    });
  }

  list.onpointerdown = event => {
    const card = event.target.closest('.section-card');
    if (!card || drag || event.button !== 0) return;
    drag = {
      card, id: event.pointerId, x: event.clientX, y: event.clientY,
      startX: event.clientX, startY: event.clientY, startScroll: body.scrollTop
    };
  };
  dialog.addEventListener('pointermove', event => {
    if (event.pointerId !== drag?.id) return;
    drag.x = event.clientX;
    drag.y = event.clientY;
    if (!drag.active) {
      if (Math.hypot(drag.x - drag.startX, drag.y - drag.startY) < 6) return;
      drag.active = true;
      drag.card.classList.add('dragging');
      drag.card.setPointerCapture(drag.id);
      requestAnimationFrame(autoScroll);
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
  dialog.querySelector('form').onsubmit = event => {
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
    current = next;
    apply(current);
    dialog.close();
    const status = get('settings-status');
    status.hidden = true;
    try {
      localStorage.setItem(storageKey, JSON.stringify(current));
    } catch {
      status.textContent = 'Layout applied for this page only. Browser storage is unavailable.';
      status.hidden = false;
    }
  };
})();
