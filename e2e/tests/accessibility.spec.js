// axe-core on every main page, light and dark. It finds only some problems:
// see the by-hand checks in TESTING.md.
const { test, expect } = require('@playwright/test');
const { AxeBuilder } = require('@axe-core/playwright');
const { signedIn, api } = require('./helpers');

test.describe.configure({ mode: 'parallel' });

const RULES = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];

/** Checks `paths` in both color schemes. Returns what's wrong, in short. */
async function problems(page, paths) {
  const found = [];
  for (const path of paths) {
    const response = await page.goto(path);
    expect(response.status(), path).toBe(200);
    for (const colorScheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme });
      const { violations } = await new AxeBuilder({ page }).withTags(RULES).analyze();
      for (const { id, nodes } of violations) {
        const first = nodes[0];
        found.push(`${path} (${colorScheme}) ${id} x${nodes.length}: ${first.html.slice(0, 160)} -- ${first.failureSummary}`);
      }
    }
  }
  return found;
}

test('signing in', async ({ page }) => {
  expect(await problems(page, ['/login'])).toEqual([]);
});

test('requesters', async ({ browser, request }) => {
  const call = await api(request, 'requester');
  const items = await call('GET', '/api/catalog');
  const id = (name) => items.find((i) => i.name.startsWith(name)).id;
  const page = await signedIn(browser, 'requester');
  await page.goto(`/catalog/${id('Loaner Device')}`);
  await page.getByRole('button', { name: 'Request this service' }).click();
  await expect(page).toHaveURL(/\/requests\//);
  const paths = ['/', '/catalog', `/catalog/${id('Password Reset')}`, `/catalog/${id('Loaner')}`,
    new URL(page.url()).pathname, '/requests', '/approvals', '/account/notifications'];
  expect(await problems(page, paths)).toEqual([]);
});

test('a form with mistakes', async ({ browser, request }) => {
  const call = await api(request, 'requester');
  const items = await call('GET', '/api/catalog');
  const page = await signedIn(browser, 'requester');
  await page.goto(`/catalog/${items.find((i) => i.name.startsWith('Loaner')).id}`);
  await page.getByRole('button', { name: 'Request this service' }).click();
  await page.locator('form.intake-form').evaluate((form) => { form.noValidate = true; });
  await page.getByRole('button', { name: 'Continue' }).click();
  await expect(page.locator('#form-errors')).toBeVisible();
  const { violations } = await new AxeBuilder({ page }).withTags(RULES).analyze();
  expect(violations.map((v) => `${v.id}: ${v.nodes[0].html}`)).toEqual([]);
});

test('admins', async ({ browser, request }) => {
  test.setTimeout(120_000);
  const call = await api(request, 'admin');
  const [item] = await call('GET', '/api/catalog');
  const [workflow] = await call('GET', '/api/workflow-definitions');
  const page = await signedIn(browser, 'admin');
  const paths = [
    'users', 'departments', 'directory', 'routing', 'catalog', `catalog/${item.id}/edit`,
    `catalog/${item.id}/checklist`, `catalog/${item.id}/approvals`, 'workflows', 'workflows/new',
    `workflows/${workflow.id}`, 'connections', 'dispatch', 'retention', 'settings', 'audit-log',
    'audit-log/check',
  ].map((path) => `/admin/${path}`);
  expect(await problems(page, ['/staff/requests', ...paths])).toEqual([]);
});

test('the workflow editor with every kind of step', async ({ browser }) => {
  const page = await signedIn(browser, 'admin');
  await page.goto('/admin/workflows/new');
  for (const button of await page.locator('[data-add-step]').all()) await button.click();
  const found = [];
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    const { violations } = await new AxeBuilder({ page }).withTags(RULES).analyze();
    found.push(...violations.map((v) => `${colorScheme} ${v.id} x${v.nodes.length}: ${v.nodes[0].html} -- ${v.nodes[0].failureSummary}`));
  }
  expect(found).toEqual([]);
});
