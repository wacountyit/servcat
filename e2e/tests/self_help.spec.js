const { test, expect } = require('@playwright/test');
const { signedIn } = require('./helpers');

const SERVICE = 'Password Reset or Account Unlock';

test('the steps come before the request', async ({ browser }) => {
  const page = await signedIn(browser, 'requester');
  await page.goto('/catalog');
  await page.getByRole('link', { name: SERVICE }).first().click();
  const request = page.getByRole('button', { name: 'Request this service' });
  await expect(request).toBeDisabled();

  const steps = page.getByRole('group', { name: 'Self-help steps' }).getByRole('checkbox');
  const count = await steps.count();
  expect(count).toBeGreaterThan(1);
  const saved = page.waitForResponse((r) => r.url().endsWith('/checklist') && r.ok());
  // By keyboard, as some people do.
  for (let i = 0; i < count; i++) {
    await steps.nth(i).focus();
    await page.keyboard.press('Space');
  }
  await expect(request).toBeEnabled();
  await saved;
  await page.reload();
  await expect(request).toBeEnabled();
  await request.click();
  await expect(page).toHaveURL(/\/requests\//);
});

test('there is a way past them', async ({ browser }) => {
  const page = await signedIn(browser, 'manager');
  await page.goto('/catalog');
  await page.getByRole('link', { name: SERVICE }).first().click();
  await page.getByText('None of these apply to me').click();
  await page.locator('.self-help-bypass button').first().click();
  await expect(page).toHaveURL(/\/requests\//);
});

test('it works without JavaScript', async ({ browser }) => {
  const page = await signedIn(browser, 'manager', { javaScriptEnabled: false });
  await page.goto('/catalog');
  await page.getByRole('link', { name: SERVICE }).first().click();
  for (const box of await page.locator('.self-help-check input').all()) await box.check();
  await page.getByRole('button', { name: 'Save my progress' }).click();
  await page.getByRole('button', { name: 'Request this service' }).click();
  await expect(page).toHaveURL(/\/requests\//);
});
