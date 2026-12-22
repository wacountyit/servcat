// An admin builds a workflow, someone requests the service, their manager
// approves it, and the ticketing system gets the ticket.
const http = require('node:http');
const { test, expect } = require('@playwright/test');
const { signedIn } = require('./helpers');

test.describe.configure({ mode: 'serial' });

const name = `Desk chair ${Date.now()}`;
const tickets = [];
let receiver;

test.beforeAll(async () => {
  receiver = http.createServer((req, res) => {
    let body = '';
    req.on('data', (part) => (body += part));
    req.on('end', () => {
      tickets.push(body);
      res.setHeader('Content-Type', 'application/json');
      res.end('{"id": "T-1"}');
    });
  });
  await new Promise((done) => receiver.listen(Number(process.env.E2E_WEBHOOK_PORT), '127.0.0.1', done));
});

test.afterAll(() => new Promise((done) => receiver.close(done)));

test('an admin builds a workflow and offers it as a service', async ({ browser }) => {
  const page = await signedIn(browser, 'admin');
  await page.goto('/admin/workflows/new');
  await page.getByLabel('Name', { exact: true }).fill(name);

  const steps = page.locator('.wf-step-card');
  // Start from nothing instead of the example.
  while (await steps.count()) await steps.first().getByRole('button', { name: 'Delete step' }).click();
  const add = async (kind, id, label) => {
    await page.getByRole('button', { name: `+ ${kind}`, exact: true }).click();
    const card = steps.nth((await steps.count()) - 1);
    await card.getByLabel('Step label').fill(label);
    await card.getByLabel('Step ID').fill(id);
    await card.getByLabel('Step ID').blur();
    return card;
  };
  const question = await add('Question', 'why', 'Why do you need it?');
  await question.getByLabel('Field key').fill('why');
  const approval = await add('Approval', 'ok', 'Manager approval');
  await approval.getByLabel('Approver').selectOption('manager_of_requester');
  const ticket = await add('Submit ticket', 'send', 'Send to IT');
  await add('End', 'done', 'Done');
  const refused = await add('End', 'no', 'Refused');
  await refused.getByLabel('Outcome').selectOption('rejected');

  await question.getByLabel('Next step').selectOption('ok');
  await approval.getByLabel('If approved').selectOption('send');
  await approval.getByLabel('If rejected').selectOption('no');
  await ticket.getByLabel('Next step').selectOption('done');
  await page.getByLabel('Send tickets to').selectOption('webhook');
  await page.getByRole('button', { name: 'Save and publish' }).click();
  await expect(page.getByText('In use').first()).toBeVisible();

  await page.goto('/admin/catalog');
  await page.getByLabel('Name', { exact: true }).fill(name);
  await page.getByRole('combobox', { name: 'Workflow', exact: true }).selectOption({ label: `${name} (v1)` });
  await page.getByRole('button', { name: 'Create catalog item' }).click();
  const row = page.getByRole('row').filter({ hasText: name });
  await expect(row.getByText('Active')).toBeVisible();
});

test('a request is approved and sent', async ({ browser }) => {
  const page = await signedIn(browser, 'requester');
  await page.goto('/catalog');
  await page.getByRole('link', { name }).first().click();
  await page.getByRole('button', { name: 'Request this service' }).click();
  await page.getByLabel('Why do you need it?').fill('Mine broke');
  await page.getByRole('button', { name: 'Continue' }).click();
  await expect(page.getByText('Pending approval')).toBeVisible();
  expect(tickets).toHaveLength(0);

  const manager = await signedIn(browser, 'manager');
  await manager.goto('/approvals');
  const card = manager.getByRole('region', { name });
  await card.getByText("What's being requested").click();
  await expect(card.getByText('Mine broke')).toBeVisible();
  await card.getByRole('button', { name: 'Reject' }).click();
  await expect(manager.getByRole('alert')).toBeVisible();
  await manager.getByRole('region', { name }).getByRole('button', { name: 'Approve' }).click();
  await expect(manager.getByRole('region', { name })).toHaveCount(0);

  await expect.poll(() => tickets.length).toBe(1);
  expect(tickets[0]).toContain('Mine broke');
  await expect(async () => {
    await page.reload();
    await expect(page.locator('.request-status')).toContainText('Completed', { timeout: 1000 });
  }).toPass();
});
