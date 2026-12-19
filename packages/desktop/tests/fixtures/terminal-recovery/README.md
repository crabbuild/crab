# Terminal recovery fixture

From `packages/desktop`, install dependencies and run the fixture with WebKit.

```sh
npm run build:services
npx playwright install webkit
E2E_SMOKE=1 npx playwright test tests/e2e/terminal-recovery.spec.ts tests/e2e/terminal-controls.spec.ts --project=e2e-smoke --workers=1
```

Playwright builds the fixture UI in its temporary directory, loads the
real service bridge, and starts isolated local shells. The recovery test
keeps a foreground process alive across renderer eviction, a service restart
and removal of the original daemon runtime. The controls tests exercise
normal and durable PTYs, broadcast input, search, and CLI presets.
