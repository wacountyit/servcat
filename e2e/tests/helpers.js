const { expect } = require('@playwright/test');

const PASSWORD = process.env.E2E_PASSWORD;

const PEOPLE = {
  admin: 'admin@example.com',
  requester: 'demo.requester@example.com',
  manager: 'demo.manager@example.com',
};

/** A page signed in as one of PEOPLE. */
async function signedIn(browser, who, options = {}) {
  const context = await browser.newContext(options);
  const page = await context.newPage();
  await page.goto('/login');
  await page.getByLabel('Email').fill(PEOPLE[who]);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Sign out' })).toBeVisible();
  return page;
}

/** Calls the API as one of PEOPLE. */
async function api(request, who) {
  const login = await request.post('/api/auth/login', {
    data: { email: PEOPLE[who], password: PASSWORD },
  });
  expect(login.ok()).toBeTruthy();
  const { access_token: token } = await login.json();
  return async (method, path, data) => {
    const response = await request.fetch(path, {
      method,
      data,
      headers: { Authorization: `Bearer ${token}` },
    });
    expect(response.ok(), `${method} ${path}: ${await response.text()}`).toBeTruthy();
    return response.status() === 204 ? null : response.json();
  };
}

module.exports = { signedIn, api };
