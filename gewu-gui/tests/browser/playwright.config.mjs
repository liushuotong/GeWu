import {availableParallelism} from 'node:os';
import {defineConfig} from '@playwright/test';

// Every test owns its temp HOME, SQLite database, mock provider and ephemeral
// ports (see fixtures.mjs), so tests are independent. Four workers keeps the
// full journey suite near ten minutes; PLAYWRIGHT_WORKERS overrides the count
// on smaller machines or when bisecting a timing-sensitive failure.
const workers = Number(process.env.PLAYWRIGHT_WORKERS) || Math.min(4, availableParallelism());

export default defineConfig({
  testDir: '.',
  workers,
  fullyParallel: true,
  timeout: 60_000,
  expect: {timeout: 8_000},
  reporter: 'line',
});
