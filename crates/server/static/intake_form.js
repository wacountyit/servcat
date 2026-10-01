// Progressive enhancement for request_detail.html's intake form: shows a
// follow-up field only while its `show_if` condition holds (e.g. "Mobile
// number" only after "Will provide own mobile number" = Yes), and disables
// the inputs of a hidden one so they aren't submitted. Without this script
// every field is shown with a hint saying when it applies, and the server
// ignores answers to fields whose condition doesn't hold -- the server's
// validation is the real check either way.
(function () {
  'use strict';

  var form = document.querySelector('.intake-form');
  if (!form) return;

  var dependents = Array.prototype.slice.call(form.querySelectorAll('[data-show-if-field]'));
  if (!dependents.length) {
    focusErrors();
    return;
  }

  function currentValues(name) {
    var inputs = form.querySelectorAll('[name="' + CSS.escape(name) + '"]');
    var values = [];
    Array.prototype.forEach.call(inputs, function (input) {
      if (input.disabled) return;
      if (input.type === 'checkbox' || input.type === 'radio') {
        if (input.checked) values.push(input.value);
      } else if (input.value !== '') {
        values.push(input.value);
      }
    });
    return values;
  }

  function holds(wrapper) {
    var expected;
    try {
      expected = JSON.parse(wrapper.getAttribute('data-show-if-equals'));
    } catch (e) {
      return true;
    }
    var values = currentValues(wrapper.getAttribute('data-show-if-field'));
    // An unchecked single checkbox submits nothing, which means false.
    if (expected === false && values.length === 0) return true;
    return values.indexOf(String(expected)) !== -1;
  }

  function apply() {
    dependents.forEach(function (wrapper) {
      var visible = holds(wrapper);
      wrapper.hidden = !visible;
      Array.prototype.forEach.call(wrapper.querySelectorAll('input, select, textarea'), function (input) {
        input.disabled = !visible;
      });
      var hint = wrapper.querySelector('.show-if-hint');
      if (hint) hint.hidden = true;
    });
  }

  function focusErrors() {
    var summary = document.getElementById('form-errors');
    if (summary) summary.focus();
  }

  form.addEventListener('change', apply);
  apply();
  focusErrors();
})();
