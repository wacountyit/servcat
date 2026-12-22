// Live behavior for the "Before you submit a request" panel on
// catalog_item.html. Progressive enhancement only: the panel is a plain
// form that already works without this (the server renders the Request
// button disabled until every required step is checked, and "Save my
// progress" posts the checks back). This script just does the same live --
// updating the progress text and the Request button as boxes are ticked,
// and saving progress in the background so a refresh keeps it.
(function () {
  'use strict';

  var form = document.getElementById('self-help-form');
  if (!form) return;

  var boxes = Array.prototype.slice.call(form.querySelectorAll('input[name="item"]'));
  var progress = document.getElementById('self-help-progress');
  var requestButton = document.getElementById('self-help-request');
  var blockedHint = document.getElementById('self-help-blocked');
  var saveButton = document.getElementById('self-help-save');
  var saveUrl = form.getAttribute('data-save-url');
  var saveTimer = null;

  function update() {
    var required = boxes.filter(function (b) { return b.hasAttribute('data-required'); });
    var done = required.filter(function (b) { return b.checked; }).length;
    var complete = done === required.length;
    progress.textContent = done + ' of ' + required.length + ' done';
    requestButton.disabled = !complete;
    if (blockedHint) blockedHint.hidden = complete;
  }

  function save() {
    clearTimeout(saveTimer);
    saveTimer = null;
    if (!window.fetch || !saveUrl) return;
    var body = new URLSearchParams(new FormData(form));
    body.delete('bypass');
    fetch(saveUrl, {
      method: 'POST',
      headers: { 'X-Requested-With': 'fetch' },
      body: body,
      credentials: 'same-origin',
      keepalive: true, // finish even if the page is being left
    }).catch(function () {
      // Saving is a convenience; the Request submission itself carries the
      // checked steps, so a failed background save loses nothing.
    });
  }

  boxes.forEach(function (box) {
    box.addEventListener('change', function () {
      update();
      clearTimeout(saveTimer);
      saveTimer = setTimeout(save, 400);
    });
  });

  window.addEventListener('pagehide', function () {
    if (saveTimer) save();
  });

  // The live updates make the no-JS round trip unnecessary.
  if (saveButton) saveButton.hidden = true;
  update();
})();
