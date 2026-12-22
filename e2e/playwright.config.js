// Run with scripts/test-e2e.sh, which starts ServCat first.
const { defineConfig } = require('@playwright/test');

module.exports = defineConfig({
  testDir: 'tests',
  timeout: 20_000,
  expect: { timeout: 10_000 },
  // Each file is on its own; the tests in a file share its data.
  fullyParallel: false,
  workers: 4,
  forbidOnly: !!process.env.CI,
  reporter: process.env.CI ? [['github'], ['list']] : 'list',
  use: {
    baseURL: process.env.E2E_BASE_URL,
    browserName: 'chromium',
    actionTimeout: 5_000,
    trace: 'retain-on-failure',
  },
});
