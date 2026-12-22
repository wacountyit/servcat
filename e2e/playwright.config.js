// Run with scripts/test-e2e.sh, which starts ServCat first.
const { defineConfig } = require('@playwright/test');

module.exports = defineConfig({
  testDir: 'tests',
  // Generous: CI machines are slow, and each accessibility test checks many
  // pages. A step that's stuck still stops at actionTimeout.
  timeout: 120_000,
  expect: { timeout: 15_000 },
  // Each file is on its own; the tests in a file share its data.
  fullyParallel: false,
  workers: 4,
  forbidOnly: !!process.env.CI,
  reporter: process.env.CI ? [['github'], ['list']] : 'list',
  use: {
    baseURL: process.env.E2E_BASE_URL,
    browserName: 'chromium',
    actionTimeout: 15_000,
    trace: 'retain-on-failure',
  },
});
