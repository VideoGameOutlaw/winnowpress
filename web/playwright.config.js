import { defineConfig } from '@playwright/test';

const port = Number(process.env.PORT ?? 4319);
export default defineConfig({
  testDir: 'tests',
  workers: 2,
  timeout: 30000,
  use: { baseURL: `http://127.0.0.1:${port}/winnowpress/`, launchOptions: { args: ['--disable-gpu'] } },
  webServer: { command: 'node serve.mjs', url: `http://127.0.0.1:${port}/winnowpress/`, env: { PORT: String(port) } },
});
