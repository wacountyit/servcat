// The "Ticket" half of admin/workflow_edit.html: which ticket fields a
// workflow fills in and with what, a preview, and the test ticket. The JSON
// textarea is what's submitted; the rows are kept in step with it. Tested by
// scripts/test-ui.sh.
(function () {
  'use strict';

  var PREVIEW_DELAY_MS = 400;
  var GENERAL_VALUES = [
    ['Service name', '{{ instance.catalog_item_name }}'],
    ["Requester's name", '{{ requester.display_name }}'],
    ["Requester's email", '{{ requester.email }}'],
    ['Request ID', '{{ instance.id }}'],
    ['All answers', '{{ answers_text }}'],
    ['Self-help tried', '{{ self_help_text }}'],
    ['Whole ticket text', '{{ ticket_body }}'],
  ];

  var known = {}; // target -> TargetField[]
  var rows = []; // { name, template, custom }
  var stash = {}; // rows by target, for switching back
  var target = '';
  var lastTemplate = null; // the row index values are inserted into
  var previewTimer = null;
  var previewRun = 0;
  var answersEdited = false;

  var form, targetEl, rowsEl, addEl, valuesEl, jsonEl, graphEl;
  var previewEl, problemEl, payloadEl, answersEl, testBtn, testResultEl;

  function main() {
    var root = document.getElementById('wf-mapping');
    if (!root) return;
    known = JSON.parse(root.getAttribute('data-fields') || '{}');
    form = document.getElementById('wf-form');
    targetEl = document.getElementById('wf-target-system');
    rowsEl = document.getElementById('wf-mapping-rows');
    addEl = document.getElementById('wf-mapping-add');
    valuesEl = document.getElementById('wf-mapping-values');
    jsonEl = document.getElementById('wf-field-mapping-json');
    graphEl = document.getElementById('wf-graph-json');
    previewEl = document.getElementById('wf-preview');
    problemEl = document.getElementById('wf-preview-problem');
    payloadEl = document.getElementById('wf-preview-payload');
    answersEl = document.getElementById('wf-answers-json');
    testBtn = document.getElementById('wf-test-ticket');
    testResultEl = document.getElementById('wf-test-result');

    target = kindOf(targetEl.value);
    var readable = readJson();
    if (readable && !rows.length) rows = defaults(target);
    if (readable) writeJson();
    render();

    targetEl.addEventListener('change', onTargetChange);
    jsonEl.addEventListener('change', function () {
      if (readJson()) render();
      schedulePreview();
    });
    graphEl.addEventListener('wf-graph', function () {
      renderValues();
      schedulePreview();
    });
    rowsEl.addEventListener('input', onRowInput);
    rowsEl.addEventListener('focusin', function (event) {
      if (event.target.getAttribute('data-part') === 'template') lastTemplate = indexOf(event.target);
    });
    rowsEl.addEventListener('click', onRemove);
    addEl.addEventListener('change', onAdd);
    valuesEl.addEventListener('click', onInsert);
    answersEl.addEventListener('input', function () {
      answersEdited = answersEl.value.trim() !== '';
      schedulePreview();
    });
    testBtn.addEventListener('click', sendTest);
    schedulePreview();
  }

  // 'jira:<connection id>' and 'jira' take the same fields.
  function kindOf(destination) {
    return destination.split(':')[0];
  }

  function fieldOf(name) {
    return (known[target] || []).find(function (f) { return f.name === name; });
  }

  function defaults(kind) {
    return (known[kind] || []).filter(function (f) { return f.required; }).map(function (f) {
      return { name: f.name, template: f.template };
    });
  }

  // ---------- JSON ----------

  function readJson() {
    var text = jsonEl.value.trim();
    var parsed;
    try {
      parsed = text ? JSON.parse(text) : {};
    } catch (err) {
      return false;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return false;
    if (Object.keys(parsed).some(function (k) { return typeof parsed[k] !== 'string'; })) return false;
    var order = (known[target] || []).map(function (f) { return f.name; });
    rows = Object.keys(parsed).map(function (name) {
      return { name: name, template: parsed[name] };
    }).sort(function (a, b) {
      var at = function (row) {
        var i = order.indexOf(row.name);
        return i === -1 ? order.length : i;
      };
      return at(a) - at(b);
    });
    rows.forEach(function (row) { row.custom = !fieldOf(row.name); });
    return true;
  }

  function writeJson() {
    var out = {};
    rows.forEach(function (row) {
      if (row.name) out[row.name] = row.template;
    });
    jsonEl.value = Object.keys(out).length ? JSON.stringify(out, null, 2) : '';
  }

  // ---------- rendering ----------

  function el(tag, attributes, children) {
    var node = document.createElement(tag);
    Object.keys(attributes || {}).forEach(function (k) {
      if (attributes[k] !== null) node.setAttribute(k, attributes[k]);
    });
    [].concat(children || []).forEach(function (child) { node.append(child); });
    return node;
  }

  function render() {
    rowsEl.replaceChildren.apply(rowsEl, rows.map(buildRow));
    renderAdd();
    renderValues();
  }

  function buildRow(row, i) {
    var field = fieldOf(row.name);
    var id = 'wf-mapping-' + i;
    var help = (field && field.help) || '';
    var template = el('textarea', {
      id: id, rows: '1', spellcheck: 'false', 'data-part': 'template',
      'aria-describedby': help ? id + '-help' : null,
    });
    template.value = row.template;
    var name;
    if (row.custom) {
      name = el('input', { type: 'text', 'data-part': 'name', placeholder: 'field name', 'aria-label': 'Field name' });
      name.value = row.name;
      template.setAttribute('aria-label', 'Value of ' + (row.name || 'the new field'));
    } else {
      name = el('label', { for: id }, row.name + (field && field.required ? ' (required)' : ''));
    }
    return el('div', { class: 'wf-mapping-row', 'data-index': i }, [
      el('div', { class: 'wf-mapping-name' }, name),
      el('div', { class: 'wf-mapping-value' },
        help ? [template, el('span', { class: 'hint', id: id + '-help' }, help)] : [template]),
      el('button', {
        type: 'button', class: 'link-button', 'data-part': 'remove',
        'aria-label': 'Remove ' + (row.name || 'the new field'),
      }, 'Remove'),
    ]);
  }

  function renderAdd() {
    if (!target) {
      addEl.replaceChildren(el('span', { class: 'hint' }, 'Choose where tickets go to fill in their fields.'));
      return;
    }
    var used = rows.map(function (r) { return r.name; });
    var select = el('select', { 'aria-label': 'Add a field' }, [el('option', { value: '' }, '+ Add a field')]);
    (known[target] || []).forEach(function (f) {
      if (used.indexOf(f.name) === -1) select.append(el('option', { value: f.name }, f.name));
    });
    select.append(el('option', { value: '*' }, 'Another field...'));
    addEl.replaceChildren(select);
  }

  function answerValues() {
    var graph;
    try {
      graph = JSON.parse(graphEl.value);
    } catch (err) {
      return [];
    }
    var found = [];
    (graph.steps || []).forEach(function (step) {
      var kind = step.kind || {};
      var fields = kind.type === 'question' ? [{ field_key: kind.field_key, label: step.label }]
        : kind.type === 'group' ? kind.fields || [] : [];
      fields.forEach(function (f) {
        if (!f || !f.field_key) return;
        var path = /^[A-Za-z_]\w*$/.test(f.field_key)
          ? 'answers.' + f.field_key : 'answers[' + JSON.stringify(f.field_key) + ']';
        found.push([f.label || f.field_key, '{{ ' + path + ' }}']);
      });
    });
    return found;
  }

  function renderValues() {
    if (!target) {
      valuesEl.replaceChildren();
      return;
    }
    var buttons = answerValues().concat(GENERAL_VALUES).map(function (v) {
      return el('button', { type: 'button', class: 'wf-value', 'data-insert': v[1], title: v[1] }, v[0]);
    });
    valuesEl.replaceChildren(
      el('p', { class: 'hint' }, 'Click a value to put it in the field you were last in:'),
      el('div', { class: 'wf-values' }, buttons));
  }

  // ---------- events ----------

  function indexOf(node) {
    return Number(node.closest('[data-index]').getAttribute('data-index'));
  }

  function changed() {
    writeJson();
    schedulePreview();
  }

  function onTargetChange() {
    var kind = kindOf(targetEl.value);
    if (kind !== target) {
      // One system's fields mean nothing to another.
      stash[target] = rows;
      target = kind;
      rows = stash[kind] || defaults(kind);
      lastTemplate = null;
      writeJson();
      render();
    }
    testResultEl.hidden = true;
    schedulePreview();
  }

  function onRowInput(event) {
    var row = rows[indexOf(event.target)];
    if (event.target.getAttribute('data-part') === 'name') row.name = event.target.value.trim();
    else row.template = event.target.value;
    changed();
  }

  function onRemove(event) {
    if (event.target.getAttribute('data-part') !== 'remove') return;
    rows.splice(indexOf(event.target), 1);
    lastTemplate = null;
    render();
    addEl.querySelector('select').focus();
    changed();
  }

  function onAdd(event) {
    var name = event.target.value;
    if (!name) return;
    var field = fieldOf(name);
    rows.push(field ? { name: name, template: field.template } : { name: '', template: '', custom: true });
    render();
    rowsEl.lastElementChild.querySelector(field ? 'textarea' : 'input').focus();
    changed();
  }

  function onInsert(event) {
    var text = event.target.getAttribute('data-insert');
    if (!text || !rows.length) return;
    var i = lastTemplate === null ? 0 : lastTemplate;
    var box = rowsEl.children[i].querySelector('textarea');
    box.setRangeText(text, box.selectionStart, box.selectionEnd, 'end');
    rows[i].template = box.value;
    box.focus();
    changed();
  }

  // ---------- preview and test ----------

  function post(url) {
    var body = new URLSearchParams(new FormData(form));
    if (answersEdited) body.set('answers_json', answersEl.value);
    return fetch(url, { method: 'POST', body: body }).then(function (response) {
      return response.json().then(function (data) {
        if (!response.ok) throw new Error(data.error || 'it didn\'t work');
        return data;
      });
    });
  }

  function schedulePreview() {
    clearTimeout(previewTimer);
    previewEl.hidden = !target;
    if (target) previewTimer = setTimeout(preview, PREVIEW_DELAY_MS);
  }

  function preview() {
    var run = ++previewRun;
    post('/admin/workflows/preview').then(function (data) {
      if (run !== previewRun) return;
      payloadEl.textContent = JSON.stringify(data.payload, null, 2);
      if (!answersEdited) answersEl.value = JSON.stringify(data.answers, null, 2);
      say(problemEl, data.warnings.join('. '), 'alert-warning');
    }, function (err) {
      if (run !== previewRun) return;
      payloadEl.textContent = '';
      say(problemEl, 'It can\'t be made into a ticket yet: ' + err.message, 'alert-warning');
    });
  }

  function say(box, message, kind) {
    box.className = 'alert ' + kind;
    box.textContent = message;
    box.hidden = !message;
  }

  function sendTest() {
    testBtn.disabled = true;
    say(testResultEl, 'Sending...', 'alert-warning');
    post('/admin/workflows/test-ticket').then(function (sent) {
      say(testResultEl, 'Created ' + sent.ticket_id + ' in ' + sent.connection + '. ', 'alert-success');
      if (/^https?:/.test(sent.url || '')) {
        testResultEl.append(el('a', { href: sent.url, target: '_blank', rel: 'noopener' }, 'Open it'));
      }
    }, function (err) {
      say(testResultEl, 'Not sent: ' + err.message, 'alert-error');
    }).then(function () {
      testBtn.disabled = false;
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', main);
  } else {
    main();
  }
})();
