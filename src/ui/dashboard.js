(() => {
  const menu = document.querySelector('.menu');
  menu.addEventListener('click', () => menu.setAttribute('aria-expanded', String(menu.getAttribute('aria-expanded') !== 'true')));
  document.querySelectorAll('[data-look]').forEach(control => {
    const look = document.documentElement.dataset;
    const key = control.dataset.look;
    const check = control.type === 'checkbox';
    if (check) control.checked = look[key] === control.value;
    else {
      control.value = look[key] || '';
      // A saved choice that no longer exists
      if (control.selectedIndex < 0) { control.value = ''; delete look[key]; }
    }
    control.disabled = false;
    control.addEventListener('change', () => {
      const value = check && !control.checked ? '' : control.value;
      if (value) look[key] = value; else delete look[key];
      try { localStorage.setItem(`octistat.${key}`, value); } catch { /* storage unavailable */ }
    });
  });
  document.querySelectorAll('[data-series]').forEach(button => {
    button.addEventListener('click', () => {
      const figure = button.closest('figure');
      figure.classList.toggle('count', button.dataset.series === 'sessions');
      figure.querySelectorAll('[data-series]').forEach(option => option.setAttribute('aria-pressed',String(option===button)));
    });
  });
  document.addEventListener('submit', event => {
    const form = event.target;
    const question = form.dataset.confirm || (form.querySelector('.btn-danger') && form.querySelector('.btn-danger').textContent.trim() + '?');
    if (question && !window.confirm(question)) event.preventDefault();
  });
  document.querySelectorAll('.dnd-account-card,.dnd-target-bucket').forEach(item => {
    item.tabIndex = 0;
    item.addEventListener('keydown', event => {
      if (event.target === item && ['Enter',' '].includes(event.key)) {
        event.preventDefault();
        item.click();
      }
    });
  });
  const tip = document.getElementById('hud-tooltip');
  if (tip) {
    // One tab stop per chart. Arrow keys step through the values in time order.
    document.querySelectorAll('.chart-svg, .polar-svg, .donut-svg, .plot').forEach(chart => {
      const marks = [...chart.querySelectorAll('[data-tip]')];
      if (!marks.length) return;
      chart.setAttribute('role','group');
      chart.setAttribute('aria-label','Chart. Use arrow keys to inspect values.' + (chart.querySelector('a[data-tip]') ? ' Press Enter to open a datapoint.' : ''));
      marks.forEach((mark,i) => mark.setAttribute('tabindex',i ? '-1' : '0'));
      marks.forEach(mark => mark.setAttribute('aria-label',mark.dataset.tip));
      chart.addEventListener('keydown', event => {
        if (event.key === 'Escape') { tip.hidden = true; return; }
        const i = marks.indexOf(event.target);
        const step = {ArrowLeft:-1,ArrowRight:1,ArrowUp:-1,ArrowDown:1}[event.key];
        if (!step || i < 0) return;
        event.preventDefault();
        const next=marks[(i+step+marks.length)%marks.length];
        marks[i].setAttribute('tabindex','-1');
        next.setAttribute('tabindex','0');
        next.focus();
      });
    });
    document.addEventListener('focusin', event => {
      const el = event.target.closest('[data-tip]');
      if (!el) return;
      tip.textContent=el.dataset.tip;
      tip.hidden=false;
      const box=el.getBoundingClientRect();
      tip.style.left=Math.max(4,Math.min(box.left,innerWidth-tip.offsetWidth-8))+'px';
      tip.style.top=Math.max(4,box.top-tip.offsetHeight-6)+'px';
    });
    document.addEventListener('focusout', () => { tip.hidden=true; });
    document.addEventListener('mouseover', (e) => {
      const el = e.target.closest('[data-tip]');
      if (!el) return;
      tip.textContent = el.getAttribute('data-tip');
      tip.hidden = false;
    });
    document.addEventListener('mousemove', (e) => {
      if (tip.hidden) return;
      const x = Math.min(window.innerWidth - tip.offsetWidth - 14, e.clientX + 14);
      const y = Math.max(10, e.clientY - tip.offsetHeight - 12);
      tip.style.left = x + 'px';
      tip.style.top = y + 'px';
    });
    document.addEventListener('mouseout', (e) => {
      const el = e.target.closest('[data-tip]');
      if (el) tip.hidden = true;
    });
  }

  // Multi-file Queue & Drag-and-Drop enhancement on /import dropzone
  const dz = document.getElementById('import-dropzone');
  const fileInput = document.getElementById('backup-file-input');
  const fileLabel = document.getElementById('selected-file-label');
  const queuedList = document.getElementById('queued-files-list');
  const addMoreBtn = document.getElementById('add-more-files-btn');
  const importSubmitBtn = document.getElementById('import-submit-btn');
  const importForm = document.getElementById('import-upload-form');

  if (dz && fileInput) {
    let queuedFiles = [];

    function fmtFileSize(bytes) {
      if (bytes >= 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + ' MB';
      if (bytes >= 1024) return Math.max(1, Math.round(bytes / 1024)) + ' KB';
      return bytes + ' B';
    }

    function syncInputAndUi() {
      // Push accumulated files from separate folders back into the single <input type="file">
      if (window.DataTransfer) {
        const dt = new DataTransfer();
        queuedFiles.forEach(f => dt.items.add(f));
        fileInput.files = dt.files;
      }

      if (queuedList) {
        while (queuedList.firstChild) queuedList.removeChild(queuedList.firstChild);
        if (queuedFiles.length === 0) {
          queuedList.hidden = true;
        } else {
          queuedList.hidden = false;
          queuedFiles.forEach((f, idx) => {
            const row = document.createElement('div');
            row.className = 'queued-file-chip';

            const meta = document.createElement('div');
            meta.className = 'queued-file-meta';

            const nameEl = document.createElement('span');
            nameEl.className = 'queued-file-name mono';
            nameEl.textContent = f.name;

            const sizeEl = document.createElement('span');
            sizeEl.className = 'queued-file-size mono';
            sizeEl.textContent = fmtFileSize(f.size);

            meta.appendChild(nameEl);
            meta.appendChild(sizeEl);

            const rmBtn = document.createElement('button');
            rmBtn.type = 'button';
            rmBtn.className = 'queued-file-remove';
            rmBtn.title = 'Remove ' + f.name;
            rmBtn.textContent = '×';
            rmBtn.addEventListener('click', (e) => {
              e.preventDefault();
              e.stopPropagation();
              queuedFiles.splice(idx, 1);
              syncInputAndUi();
            });

            row.appendChild(meta);
            row.appendChild(rmBtn);
            queuedList.appendChild(row);
          });
        }
      }

      if (fileLabel) {
        if (queuedFiles.length === 0) {
          fileLabel.textContent = 'No files queued yet';
        } else if (queuedFiles.length === 1) {
          fileLabel.textContent = '1 file queued — click again or drop another file to add more';
        } else {
          fileLabel.textContent = queuedFiles.length + ' files queued — ready to import together';
        }
      }

      if (importSubmitBtn) {
        importSubmitBtn.disabled = queuedFiles.length === 0;
        importSubmitBtn.textContent = queuedFiles.length > 1
          ? `Import (${queuedFiles.length} files)`
          : 'Import';
      }
    }

    function appendFiles(fileList) {
      Array.from(fileList || []).forEach(f => {
        const dup = queuedFiles.some(
          existing => existing.name === f.name && existing.size === f.size && existing.lastModified === f.lastModified
        );
        if (!dup) queuedFiles.push(f);
      });
      syncInputAndUi();
    }

    ['dragenter', 'dragover'].forEach(ev => dz.addEventListener(ev, (e) => {
      e.preventDefault();
      dz.classList.add('dz-active');
    }));
    ['dragleave', 'drop'].forEach(ev => dz.addEventListener(ev, (e) => {
      e.preventDefault();
      dz.classList.remove('dz-active');
    }));
    dz.addEventListener('drop', (e) => {
      if (e.dataTransfer && e.dataTransfer.files.length > 0) {
        appendFiles(e.dataTransfer.files);
      }
    });
    fileInput.addEventListener('change', () => {
      if (fileInput.files.length > 0) {
        appendFiles(fileInput.files);
      }
    });
    if (addMoreBtn) {
      addMoreBtn.addEventListener('click', () => fileInput.click());
    }
    if (importForm) {
      importForm.addEventListener('submit', (e) => {
        if (queuedFiles.length === 0) {
          e.preventDefault();
          return;
        }
        if (importSubmitBtn) {
          importSubmitBtn.disabled = true;
          importSubmitBtn.textContent = `Importing ${queuedFiles.length} file${queuedFiles.length > 1 ? 's' : ''}…`;
        }
      });
    }
    syncInputAndUi();
  }

  // Instant client-side quick filter on tables with [data-quick-filter]
  document.querySelectorAll('[data-quick-filter]').forEach(inp => {
    const targetId = inp.getAttribute('data-quick-filter');
    const table = document.getElementById(targetId);
    if (!table) return;
    inp.addEventListener('input', () => {
      const q = inp.value.trim().toLowerCase();
      table.querySelectorAll('tbody tr:not(.group-toggle-row)').forEach(tr => {
        tr.hidden = q.length > 0 && !tr.textContent.toLowerCase().includes(q);
      });
      // A search also looks inside collapsed groups; clearing it restores them.
      table.querySelectorAll('[data-group-toggle]').forEach(btn => {
        const group = document.getElementById(btn.dataset.groupToggle);
        group.hidden = q.length === 0 && btn.getAttribute('aria-expanded') !== 'true';
        btn.closest('tr').hidden = q.length > 0;
      });
    });
  });

  // Collapsible sections and table groups keep their state across reloads
  const foldKey = name => `octistat:fold:${name}`;
  const readFold = name => {
    try { return localStorage.getItem(foldKey(name)); } catch { return null; }
  };
  const saveFold = (name, open) => {
    try { localStorage.setItem(foldKey(name), open ? '1' : '0'); } catch { /* storage unavailable */ }
  };

  document.querySelectorAll('[data-group-toggle]').forEach(btn => {
    const name = btn.dataset.groupToggle;
    const group = document.getElementById(name);
    const setOpen = open => {
      btn.setAttribute('aria-expanded', String(open));
      group.hidden = !open;
    };
    const saved = readFold(name);
    if (saved !== null) setOpen(saved === '1');
    btn.addEventListener('click', () => {
      const open = btn.getAttribute('aria-expanded') !== 'true';
      setOpen(open);
      saveFold(name, open);
    });
  });

  document.querySelectorAll('details[data-remember]').forEach(details => {
    const name = details.dataset.remember;
    const saved = readFold(name);
    if (saved !== null) details.open = saved === '1';
    // The click fires before the browser flips the open state.
    details.querySelector(':scope > summary').addEventListener('click', () => saveFold(name, !details.open));
  });

  // Links to a collapsed section open it first
  const revealHash = hash => {
    const target = hash.length > 1 && document.getElementById(hash.slice(1));
    const details = target && target.closest('details[data-remember]');
    if (!details) return;
    details.open = true;
    saveFold(details.dataset.remember, true);
    target.scrollIntoView();
  };
  document.querySelectorAll('a[href^="#"]').forEach(link => {
    link.addEventListener('click', () => revealHash(link.hash));
  });
  window.addEventListener('hashchange', () => revealHash(location.hash));
  revealHash(location.hash);

  // =========================================================================
  // Drag-and-Drop Multi-Import Account Card Merger
  // =========================================================================
  const dndBoard = document.getElementById('dnd-board');
  const applyBtn = document.getElementById('dnd-apply-btn');
  const resetBtn = document.getElementById('dnd-reset-btn');
  const suggestBtn = document.getElementById('dnd-auto-suggest-btn');
  const changesInput = document.getElementById('dnd-changes-input');
  const filterInput = document.getElementById('dnd-card-filter');

  if (dndBoard && applyBtn && changesInput) {
    const initialLinks = JSON.parse(dndBoard.getAttribute('data-initial-links') || '[]');
    const suggestions = JSON.parse(dndBoard.getAttribute('data-suggestions') || '[]');

    const savedMap = new Map();
    initialLinks.forEach(l => savedMap.set(l.source, l.target));
    let workingMap = new Map(savedMap);

    const cardById = new Map();
    dndBoard.querySelectorAll('.dnd-account-card').forEach(card => {
      cardById.set(card.getAttribute('data-source-id'), card);
    });

    const poolById = new Map();
    dndBoard.querySelectorAll('.dnd-pool-list').forEach(pool => {
      poolById.set(pool.getAttribute('data-pool-id'), pool);
    });

    const trayByTarget = new Map();
    dndBoard.querySelectorAll('.dnd-bucket-tray').forEach(tray => {
      trayByTarget.set(tray.getAttribute('data-tray-for'), tray);
    });

    // Current users can nest inside each other, taking their own cards along
    const bucketById = new Map();
    dndBoard.querySelectorAll('.dnd-target-bucket').forEach(bucket => {
      bucketById.set(bucket.getAttribute('data-target-id'), bucket);
    });
    const buckets = [...bucketById.values()];
    const grid = dndBoard.querySelector('.dnd-targets-grid');
    const isAccount = id => cardById.has(id) || bucketById.has(id);
    const canNest = (srcId, targetId) => {
      const seen = new Set();
      for (let id = targetId; id && !seen.has(id); id = workingMap.get(id)) {
        if (id === srcId) return false;
        seen.add(id);
      }
      return isAccount(srcId);
    };
    const nest = (srcId, targetId) => {
      if (!canNest(srcId, targetId)) return;
      workingMap.set(srcId, targetId);
      selectedSourceId = null;
      syncDomFromState();
    };
    const release = srcId => {
      workingMap.delete(srcId);
      selectedSourceId = null;
      syncDomFromState();
    };

    let selectedSourceId = null;

    function syncBuckets() {
      const homeFor = id => trayByTarget.get(workingMap.get(id)) || grid;
      // Return moved users to the grid first, so swapping two never nests one in itself
      buckets.forEach((bucket, i) => {
        if (bucket.parentElement === homeFor(bucket.dataset.targetId) || bucket.parentElement === grid) return;
        grid.insertBefore(bucket, buckets.slice(i + 1).find(b => b.parentElement === grid) || null);
      });
      bucketById.forEach((bucket, id) => {
        const home = homeFor(id);
        if (bucket.parentElement !== home) home.appendChild(bucket);
        bucket.classList.toggle('is-nested', home !== grid);
        bucket.classList.toggle('is-staged', workingMap.get(id) !== savedMap.get(id));
        bucket.classList.toggle('is-selected', selectedSourceId === id);
      });
    }

    function syncDomFromState() {
      syncBuckets();
      // Move each card either into its assigned Current User tray OR back to its home Import Pool
      cardById.forEach((card, srcId) => {
        const assignedTarget = workingMap.get(srcId);
        const savedTarget = savedMap.get(srcId);

        card.classList.remove('is-docked', 'is-docked-saved', 'is-docked-staged', 'is-unlink-staged', 'is-selected');
        if (selectedSourceId === srcId) {
          card.classList.add('is-selected');
        }

        if (assignedTarget && trayByTarget.has(assignedTarget)) {
          const tray = trayByTarget.get(assignedTarget);
          if (card.parentElement !== tray) {
            tray.appendChild(card);
          }
          card.classList.add('is-docked');
          if (savedTarget === assignedTarget) {
            card.classList.add('is-docked-saved');
          } else {
            card.classList.add('is-docked-staged');
          }
        } else {
          const homeId = card.getAttribute('data-home-pool');
          const homePool = poolById.get(homeId);
          if (homePool && card.parentElement !== homePool) {
            homePool.appendChild(card);
          }
          if (savedTarget) {
            card.classList.add('is-unlink-staged');
          }
        }
      });

      // Toggle empty slot placeholder inside each Current User bucket
      trayByTarget.forEach((tray) => {
        const emptySlot = tray.querySelector('.dnd-empty-slot');
        const hasCards = tray.querySelector('.dnd-account-card, .dnd-target-bucket') !== null;
        if (emptySlot) emptySlot.hidden = hasCards;
        const bucket = tray.closest('.dnd-target-bucket');
        if (bucket) bucket.classList.toggle('has-docked-cards', hasCards);
      });

      // Update unassigned badge counts on each Import Column
      poolById.forEach((pool, poolId) => {
        const badge = dndBoard.querySelector(`[data-unassigned-count="${poolId}"]`);
        if (badge) {
          const remaining = pool.querySelectorAll('.dnd-account-card').length;
          badge.textContent = `${remaining} UNASSIGNED`;
        }
      });

      // Compute diff vs savedMap
      const links = [];
      const unlinks = [];
      savedMap.forEach((savedTgt, src) => {
        const curTgt = workingMap.get(src);
        if (!curTgt) {
          unlinks.push(src);
        } else if (curTgt !== savedTgt) {
          links.push({ source_user_id: src, target_user_id: curTgt });
        }
      });
      workingMap.forEach((curTgt, src) => {
        if (!savedMap.has(src)) {
          links.push({ source_user_id: src, target_user_id: curTgt });
        }
      });

      const total = links.length + unlinks.length;
      changesInput.value = JSON.stringify({ links, unlinks });
      applyBtn.disabled = total === 0;
      // Combining two current users also shares their history at sign-in
      if (links.some(l => bucketById.has(l.source_user_id))) {
        applyBtn.form.dataset.confirm = 'Combine these accounts? Anyone who signs in with one of them will see the history of all accounts combined with it. You can separate them later.';
      } else {
        delete applyBtn.form.dataset.confirm;
      }
      applyBtn.textContent = `Save matches (${total})`;
      if (resetBtn) resetBtn.hidden = total === 0;
    }

    // Native HTML5 Drag & Drop Events
    let draggedSourceId = null;

    cardById.forEach((card, srcId) => {
      card.addEventListener('dragstart', (e) => {
        e.stopPropagation();
        draggedSourceId = srcId;
        card.classList.add('is-dragging');
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData('text/plain', srcId);
        }
      });

      card.addEventListener('dragend', () => {
        draggedSourceId = null;
        card.classList.remove('is-dragging');
        dndBoard.querySelectorAll('.is-drag-over').forEach(el => el.classList.remove('is-drag-over'));
      });

      // Click-to-select fallback (also works smoothly on mobile/touch!)
      card.addEventListener('click', (e) => {
        if (e.target.closest('button, form, a')) return;
        e.stopPropagation();
        selectedSourceId = (selectedSourceId === srcId) ? null : srcId;
        syncDomFromState();
      });

      // Undock `×` button returns card to its home Import Column
      const undockBtn = card.querySelector('.dnd-undock-btn');
      if (undockBtn) {
        undockBtn.addEventListener('click', (e) => {
          e.stopPropagation();
          release(srcId);
        });
      }
    });

    // Drop onto Current User Buckets
    dndBoard.querySelectorAll('.dnd-target-bucket').forEach(bucket => {
      const targetId = bucket.getAttribute('data-target-id');

      bucket.addEventListener('dragstart', (e) => {
        e.stopPropagation();
        draggedSourceId = targetId;
        bucket.classList.add('is-dragging');
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData('text/plain', targetId);
        }
      });

      bucket.addEventListener('dragend', () => {
        draggedSourceId = null;
        bucket.classList.remove('is-dragging');
        dndBoard.querySelectorAll('.is-drag-over').forEach(el => el.classList.remove('is-drag-over'));
      });

      bucket.querySelector('.dnd-bucket-head .dnd-undock-btn').addEventListener('click', (e) => {
        e.stopPropagation();
        release(targetId);
      });

      bucket.addEventListener('dragover', (e) => {
        e.stopPropagation();
        dndBoard.querySelectorAll('.is-drag-over').forEach(el => {
          if (el !== bucket) el.classList.remove('is-drag-over');
        });
        if (draggedSourceId && !canNest(draggedSourceId, targetId)) return;
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
        bucket.classList.add('is-drag-over');
      });

      bucket.addEventListener('dragleave', (e) => {
        if (!bucket.contains(e.relatedTarget)) {
          bucket.classList.remove('is-drag-over');
        }
      });

      bucket.addEventListener('drop', (e) => {
        e.preventDefault();
        e.stopPropagation();
        bucket.classList.remove('is-drag-over');
        const srcId = draggedSourceId || (e.dataTransfer && e.dataTransfer.getData('text/plain'));
        if (srcId) nest(srcId, targetId);
      });

      // Click to select a user, or to drop the selected account into it
      bucket.addEventListener('click', (e) => {
        if (e.target.closest('a, button, form, .dnd-account-card')) return;
        e.stopPropagation();
        if (selectedSourceId && selectedSourceId !== targetId) {
          nest(selectedSourceId, targetId);
        } else {
          selectedSourceId = selectedSourceId ? null : targetId;
          syncDomFromState();
        }
      });
    });

    // Drop a nested user on the space between users to separate it
    if (grid) {
      grid.addEventListener('dragover', (e) => {
        if (bucketById.has(draggedSourceId)) e.preventDefault();
      });
      grid.addEventListener('drop', (e) => {
        if (!bucketById.has(draggedSourceId)) return;
        e.preventDefault();
        release(draggedSourceId);
      });
    }

    // Drop back onto any Left Import Column to unmerge / return card to unassigned pool
    dndBoard.querySelectorAll('.dnd-import-col').forEach(col => {
      col.addEventListener('dragover', (e) => {
        e.preventDefault();
        col.classList.add('is-drag-over');
      });
      col.addEventListener('dragleave', (e) => {
        if (!col.contains(e.relatedTarget)) {
          col.classList.remove('is-drag-over');
        }
      });
      col.addEventListener('drop', (e) => {
        e.preventDefault();
        col.classList.remove('is-drag-over');
        const srcId = draggedSourceId || (e.dataTransfer && e.dataTransfer.getData('text/plain'));
        if (srcId && isAccount(srcId)) release(srcId);
      });
    });

    if (suggestBtn) {
      suggestBtn.addEventListener('click', () => {
        suggestions.forEach(s => {
          if (s.source && s.target && cardById.has(s.source) && trayByTarget.has(s.target)) {
            if (!workingMap.has(s.source)) {
              workingMap.set(s.source, s.target);
            }
          }
        });
        syncDomFromState();
      });
    }

    if (resetBtn) {
      resetBtn.addEventListener('click', () => {
        workingMap = new Map(savedMap);
        selectedSourceId = null;
        syncDomFromState();
      });
    }

    if (filterInput) {
      filterInput.addEventListener('input', () => {
        const q = filterInput.value.trim().toLowerCase();
        cardById.forEach((card) => {
          if (card.classList.contains('is-docked')) {
            card.hidden = false;
            return;
          }
          card.hidden = q.length > 0 && !card.textContent.toLowerCase().includes(q);
        });
        dndBoard.querySelectorAll('.dnd-target-bucket').forEach(bucket => {
          bucket.hidden = q.length > 0 && !bucket.classList.contains('is-nested') && !bucket.textContent.toLowerCase().includes(q);
        });
      });
    }

    syncDomFromState();
  }

  const live = document.querySelector('[data-widget="live"]');
  if (live) {
    let busy = false;
    // Replacing a field mid-composition would cancel IME input.
    let composing = false;
    document.addEventListener('compositionstart', () => { composing = true; });
    document.addEventListener('compositionend', () => { composing = false; });
    // Message forms belong to a playback session, which can outlive the current item.
    const messageForms = root => new Map(
      [...root.querySelectorAll('form[action="/api/v1/streams/message"]')].map(form => [
        JSON.stringify([form.elements.server_id.value, form.elements.session_id.value]), form
      ])
    );
    const refreshLive = async () => {
      if (busy || document.hidden) return;
      busy = true;
      try {
        const response = await fetch('/partials/live', {
          credentials: 'same-origin',
          headers: { Accept: 'text/html' }
        });
        if (!response.ok) return;
        const html = await response.text();
        const wrap = document.createElement('div');
        wrap.innerHTML = html;
        const next = wrap.querySelector('[data-widget="live"]');
        const current = document.querySelector('#home-panels [data-widget="live"]')
          || document.querySelector('[data-widget="live"]');
        if (!next || !current || composing) return;
        const open = new Set([...current.querySelectorAll('details.stream[open]')].map(node => node.dataset.session));
        // Carry message forms over so typed text, focus and the caret survive.
        const focused = document.activeElement;
        const caret = focused && focused.matches('input[name="text"]')
          ? [focused.selectionStart, focused.selectionEnd, focused.selectionDirection] : null;
        const oldForms = messageForms(current);
        const keepOpen = [];
        messageForms(next).forEach((form, key) => {
          const old = oldForms.get(key);
          if (!old) return;
          if (old.elements.text.value || old.contains(focused)) {
            if (old.closest('details.stream').open) keepOpen.push(form.closest('details.stream'));
          }
          form.replaceWith(old);
        });
        current.replaceWith(next);
        document.querySelectorAll('[data-widget="live"]').forEach(node => {
          if (node !== next) node.remove();
        });
        next.querySelectorAll('details.stream').forEach(node => {
          if (open.has(node.dataset.session) || keepOpen.includes(node)) node.open = true;
        });
        document.dispatchEvent(new Event('octistat:live'));
        if (focused && focused !== document.activeElement && next.contains(focused)) {
          focused.focus({ preventScroll: true });
          if (caret) focused.setSelectionRange(...caret);
        }
      } catch {
        // Keep the last rendered streams if a refresh fails.
      } finally {
        busy = false;
      }
    };
    try {
      const events = new EventSource('/api/v1/events');
      events.onmessage = () => { refreshLive(); };
    } catch {
      // Polling below still updates the panel if EventSource is unavailable.
    }
    setInterval(refreshLive, 5000);
  }

  const detect = document.getElementById('time-zone-detect');
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  if (detect && zone) {
    detect.hidden = false;
    detect.title = zone;
    detect.addEventListener('click', () => {
      document.getElementById('time-zone-name').value = zone;
    });
  }
})();
