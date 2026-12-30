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
    metrics: metrics.map(node => node.dataset.metric), fields: Object.keys(fields)
  };
  const defaults = {
    ...all, metrics: all.metrics.slice(0, 8), fields: ['client', 'times', 'trends']
  };
  const compact = {
    order: all.order, sections: ['live','summary','daily','preferences','viewers'],
    metrics: all.metrics.slice(0, 4), fields: []
  };

  function valid(layout) {
    return layout && Object.keys(all).every(key =>
      Array.isArray(layout[key]) && layout[key].every(id => all[key].includes(id))
      && new Set(layout[key]).size === layout[key].length
    ) && layout.order.length === all.order.length && layout.sections.length > 0
      && (!layout.sections.includes('summary') || layout.metrics.length > 0);
  }

  function apply(layout) {
    const panels = layout.order.map(id => widgets.get(id));
    const shown = [...home.children].filter(node => node.dataset.widget);
    // Moving a panel drops focus inside it, so only move them when the order changes.
    if (panels.some((panel, index) => panel !== shown[index])) home.append(...panels);
    for (const id of layout.order) widgets.get(id).hidden = !layout.sections.includes(id);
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
      all.order.forEach((id, index) => {
        if (saved.order.includes(id)) return;
        saved.order.splice(saved.order.indexOf(all.order[index - 1]) + 1, 0, id);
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
    const list = get('section-options');
    list.replaceChildren();
    for (const id of layout.order) {
      const panel = widgets.get(id);
      const name = panel.dataset.name || panel.querySelector('h2').textContent;
      const row = document.createElement('div');
      row.append(option(id, name, layout.sections));
      for (const up of [true, false]) {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'btn';
        button.textContent = up ? '↑' : '↓';
        button.setAttribute('aria-label', 'Move ' + name + (up ? ' up' : ' down'));
        button.onclick = () => {
          if (up) row.previousElementSibling?.before(row);
          else row.nextElementSibling?.after(row);
          button.focus();
        };
        row.append(button);
      }
      list.append(row);
    }
  }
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
      metrics: values('#metric-options :checked'), fields: values('#field-options :checked')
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
