import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { emit, TauriEvent } from '@tauri-apps/api/event';
import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';
import ts from 'typescript';

const source = new URL('../src/', import.meta.url).href;
const hookUrl = new URL('hooks/usePermissions.ts', source).href;
const hooksKey = Symbol.for('bento-permissions-test-hooks');
const mockReact = `data:text/javascript,${encodeURIComponent(`
  export const { useState, useRef, useCallback, useEffect } = globalThis[Symbol.for(${JSON.stringify(hooksKey.description)})];
`)}`;
let activeHooks;
globalThis[hooksKey] = {
  useState: (...args) => activeHooks.useState(...args),
  useRef: (...args) => activeHooks.useRef(...args),
  useCallback: (...args) => activeHooks.useCallback(...args),
  useEffect: (...args) => activeHooks.useEffect(...args),
};
const loader = registerHooks({
  resolve(specifier, context, next) {
    if (context.parentURL === hookUrl && specifier === 'react') {
      return { shortCircuit: true, url: mockReact };
    }
    if (context.parentURL?.startsWith(source) && specifier.startsWith('.')) {
      for (const extension of ['.ts', '.tsx']) {
        const candidate = new URL(specifier + extension, context.parentURL);
        if (existsSync(candidate)) return next(candidate.href, context);
      }
    }
    return next(specifier, context);
  },
  load(url, context, next) {
    if (url.startsWith(source) && url.endsWith('.tsx')) {
      const { outputText } = ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
        fileName: url,
        compilerOptions: { module: ts.ModuleKind.ESNext, jsx: ts.JsxEmit.ReactJSX },
      });
      return { shortCircuit: true, format: 'module', source: outputText };
    }
    return next(url, context);
  },
});
const { usePermissions } = await import(hookUrl);
const { PermissionsSettings } = await import('../src/components/SettingsDialog.tsx');
loader.deregister();
delete globalThis[hooksKey];

function renderPermissionsHook() {
  const slots = [];
  const effects = [];
  let cursor;

  function slot() {
    const index = cursor++;
    return slots[index] ??= {};
  }

  function memoize(dependencies, update) {
    const current = slot();
    if (!current.dependencies || dependencies.some((value, index) => !Object.is(value, current.dependencies[index]))) {
      current.dependencies = dependencies;
      update(current);
    }
    return current;
  }

  return {
    render(enabled) {
      cursor = 0;
      activeHooks = {
        useState(initial) {
          const current = slot();
          if (!current.set) {
            current.value = typeof initial === 'function' ? initial() : initial;
            current.set = next => { current.value = typeof next === 'function' ? next(current.value) : next; };
          }
          return [current.value, current.set];
        },
        useRef(initial) {
          const current = slot();
          return current.ref ??= { current: initial };
        },
        useCallback(callback, dependencies) {
          return memoize(dependencies, current => { current.value = callback; }).value;
        },
        useEffect(effect, dependencies) {
          memoize(dependencies, current => effects.push(() => {
            current.cleanup?.();
            current.cleanup = effect();
          }));
        },
      };
      try {
        return usePermissions(enabled);
      } finally {
        activeHooks = undefined;
        for (const effect of effects.splice(0)) effect();
      }
    },
    dispose() {
      for (const current of slots) current.cleanup?.();
    },
  };
}

const settle = () => new Promise(resolve => setImmediate(resolve));
const markup = permissions => renderToStaticMarkup(createElement(PermissionsSettings, { permissions }));

async function setup(t, { status = {}, commands = {}, enabled = true } = {}) {
  const batch = {
    fullDiskAccess: 'denied', desktop: 'unknown', documents: 'unknown', downloads: 'unknown',
    screenCapture: 'denied', accessibility: 'denied', automation: 'unknown', ...status,
  };
  const calls = [];
  globalThis.window = { crypto };
  globalThis.isTauri = true;
  mockWindows('main');
  mockIPC((command, args) => {
    calls.push([command, args]);
    if (commands[command]) return commands[command](args, { ...batch });
    if (command === 'permissions_status') return { ...batch };
    if (command === 'permissions_restart_recheck_pending') return false;
    if (command === 'permissions_clear_restart_recheck') return undefined;
    assert.fail(`意外的 IPC 调用 ${command}`);
  }, { shouldMockEvents: true });
  const hook = renderPermissionsHook();
  t.after(async () => {
    hook.dispose();
    await settle();
    delete globalThis.window;
    delete globalThis.isTauri;
  });
  const render = (on = enabled) => hook.render(on);
  render();
  await settle();
  return {
    render, calls, batch,
    focus: async () => {
      await emit(TauriEvent.WINDOW_FOCUS);
      await settle();
    },
  };
}

test('拒绝屏幕录制授权时保留未授权，确认开关前不能重启', async t => {
  const { render, calls } = await setup(t, { commands: { permission_request: () => 'denied' } });
  await render().request('screenCapture');
  const permissions = render();
  assert.equal(permissions.getStatus('screenCapture'), 'denied');
  assert.match(markup(permissions), /请确认已在系统设置中为 Bento 开启屏幕录制/);
  assert.doesNotMatch(markup(permissions), /重启 Bento 生效|重启并复检/);
  await permissions.restart();
  assert.deepEqual(calls.map(([command]) => command), ['permissions_status', 'permission_request', 'permissions_status']);
});

test('系统设置返回时保留焦点检测的未授权，手动确认后可以重启并复检', async t => {
  const opened = Promise.withResolvers();
  const { render, calls, batch, focus } = await setup(t, {
    status: { screenCapture: 'unknown' },
    commands: { permission_open_settings: () => opened.promise, permissions_restart: () => undefined },
  });
  const opening = render().openSettings('screenCapture');
  batch.screenCapture = 'denied';
  await focus();
  assert.equal(render().getStatus('screenCapture'), 'denied');
  opened.resolve();
  await opening;
  assert.equal(render().getStatus('screenCapture'), 'denied');
  assert.doesNotMatch(markup(render()), /重启 Bento 生效|重启并复检/);
  render().confirmScreenCaptureToggle();
  assert.equal(render().getStatus('screenCapture'), 'denied');
  assert.match(markup(render()), /重启并复检/);
  assert.doesNotMatch(markup(render()), /重启 Bento 生效/);
  await render().restart();
  assert.deepEqual(calls.at(-1), ['permissions_restart', {}]);
});

test('已确认的授权可以重启生效，之后检测到未授权时撤回该操作', async t => {
  const { render, batch, focus } = await setup(t, {
    commands: { permission_request: () => 'granted' },
  });
  batch.screenCapture = 'granted';
  await render().request('screenCapture');
  assert.match(markup(render()), /重启 Bento 生效/);
  batch.screenCapture = 'denied';
  await focus();
  assert.equal(render().getStatus('screenCapture'), 'denied');
  assert.doesNotMatch(markup(render()), /重启 Bento 生效|重启并复检/);
});

test('应用启动时静默复检屏幕录制权限', async t => {
  const { render, calls } = await setup(t, {
    enabled: false, commands: { permission_recheck: () => 'granted' },
  });
  assert.deepEqual(calls, [
    ['permissions_restart_recheck_pending', {}],
    ['permission_recheck', { permission: 'screenCapture' }],
  ]);
  assert.equal(render().getStatus('screenCapture'), 'granted');
  assert.equal(render().screenCaptureRestart, null);
});

test('文件夹复检只探测指定目录，保留其他目录和检测中的上次结果', async t => {
  const pending = Promise.withResolvers();
  const { render, calls, focus } = await setup(t, {
    commands: {
      permission_request: () => 'denied',
      permission_recheck: ({ permission }) => {
        if (permission === 'desktop') return pending.promise;
        return permission === 'documents' ? 'granted' : 'unknown';
      },
      permission_open_settings: () => undefined,
    },
  });
  await render().request('desktop');
  await render().request('downloads');
  await render().openSettings('desktop');
  await focus();
  assert.match(markup(render()), /重新检测桌面、文稿或下载文件夹时，macOS 可能弹出授权提示/);
  assert.match(markup(render()), /上次检测 · 未授权/);

  const previousCallCount = calls.length;
  const rechecking = render().recheck('desktop');
  assert.equal(render().getStatus('desktop'), 'denied');
  assert.equal(render().isLastFolderCheck('desktop'), true);
  assert.equal(render().isActing, true);
  pending.resolve('granted');
  await rechecking;
  await render().recheck('documents');
  await render().recheck('downloads');
  assert.deepEqual(calls.slice(previousCallCount), [
    ['permission_recheck', { permission: 'desktop' }],
    ['permission_recheck', { permission: 'documents' }],
    ['permission_recheck', { permission: 'downloads' }],
  ]);
  assert.equal(render().getStatus('desktop'), 'granted');
  assert.equal(render().getStatus('documents'), 'granted');
  assert.equal(render().getStatus('downloads'), 'denied');
  assert.match(markup(render()), /上次检测 · 已授权/);
});

test('完全磁盘访问区分无法检测和未授权', async t => {
  const { render, batch } = await setup(t, { status: { fullDiskAccess: 'unavailable' } });
  assert.equal(render().getStatus('fullDiskAccess'), 'unavailable');
  assert.match(markup(render()), /完全磁盘访问<\/span>.*?无法检测/);
  batch.fullDiskAccess = 'denied';
  await render().recheck('fullDiskAccess');
  assert.equal(render().getStatus('fullDiskAccess'), 'denied');
  assert.match(markup(render()), /完全磁盘访问<\/span>.*?未授权/);
});

test('自动化运行主动复检，保留新结果并显示 System Events 启动错误', async t => {
  const passiveCheck = Promise.withResolvers();
  let delayedBatch = false;
  let launchFailed = false;
  const { render, calls, batch, focus } = await setup(t, {
    commands: {
      permissions_status: (_, current) => delayedBatch ? passiveCheck.promise : current,
      permission_recheck: () => {
        if (launchFailed) return Promise.reject('无法启动 System Events，暂时无法检测自动化权限，请稍后重试。');
        return 'granted';
      },
    },
  });
  delayedBatch = true;
  await focus();
  await render().recheck('automation');
  assert.deepEqual(calls.at(-1), ['permission_recheck', { permission: 'automation' }]);
  assert.equal(render().getStatus('automation'), 'granted');
  passiveCheck.resolve({ ...batch });
  await settle();
  assert.equal(render().getStatus('automation'), 'granted');

  launchFailed = true;
  await render().recheck('automation');
  assert.equal(render().actionError.permission, 'automation');
  assert.match(markup(render()), /无法启动 System Events，暂时无法检测自动化权限/);
  assert.equal(render().getStatus('automation'), 'granted');
});


test('从系统设置授予屏幕录制后显示重启生效', async t => {
  const { render, batch, focus } = await setup(t, {
    commands: { permission_open_settings: () => undefined },
  });
  await render().openSettings('screenCapture');
  assert.doesNotMatch(markup(render()), /重启 Bento 生效/);
  batch.screenCapture = 'granted';
  await focus();
  assert.equal(render().getStatus('screenCapture'), 'granted');
  assert.equal(render().screenCaptureRestart, 'activate');
  assert.match(markup(render()), /重启 Bento 生效/);
});

test('完全磁盘访问已授权时，文件夹状态跟随最新整页检测', async t => {
  const { render, batch, focus } = await setup(t, {
    commands: { permission_request: () => 'denied' },
  });
  await render().request('desktop');
  assert.match(markup(render()), /上次检测 · 未授权/);
  Object.assign(batch, { fullDiskAccess: 'granted', desktop: 'granted', documents: 'granted', downloads: 'granted' });
  await focus();
  assert.equal(render().getStatus('desktop'), 'granted');
  assert.equal(render().isLastFolderCheck('desktop'), false);
  assert.doesNotMatch(markup(render()), /上次检测/);
  assert.doesNotMatch(markup(render()), /请求授权（桌面）/);
});

test('重启并复检只请求原生重启，确认后的标记由原生端写入', async t => {
  const { render, calls } = await setup(t, {
    commands: { permission_request: () => 'denied', permissions_restart: () => undefined },
  });
  await render().request('screenCapture');
  render().confirmScreenCaptureToggle();
  await render().restart();
  assert.deepEqual(calls.at(-1), ['permissions_restart', {}]);
});

test('重启后读到原生标记时显示复检结果，点知道了才清除标记', async t => {
  const { render, calls } = await setup(t, {
    enabled: false,
    commands: { permissions_restart_recheck_pending: () => true, permission_recheck: () => 'denied' },
  });
  assert.equal(render().restartRecheck, 'denied');
  assert.match(markup(render()), /重启后复检：屏幕录制未授权/);
  assert.ok(!calls.some(([command]) => command === 'permissions_clear_restart_recheck'));
  render(true);
  await settle();
  assert.ok(!calls.some(([command]) => command === 'permissions_clear_restart_recheck'));
  render(true).dismissRestartRecheck();
  await settle();
  assert.equal(render(true).restartRecheck, null);
  assert.doesNotMatch(markup(render(true)), /重启后复检/);
  assert.equal(calls.filter(([command]) => command === 'permissions_clear_restart_recheck').length, 1);
});

test('重启失败时显示错误', async t => {
  const { render } = await setup(t, {
    status: { screenCapture: 'granted' },
    commands: { permission_request: () => 'granted', permissions_restart: () => Promise.reject('boom') },
  });
  await render().request('screenCapture');
  await render().restart();
  assert.match(render().actionError.message, /重启 Bento 失败/);
});

test('重启后复检失败的错误不被整页检测清除', async t => {
  const { render } = await setup(t, {
    enabled: false,
    commands: { permissions_restart_recheck_pending: () => true, permission_recheck: () => Promise.reject('ipc down') },
  });
  assert.equal(render().restartRecheck, 'unknown');
  render(true);
  await settle();
  assert.equal(render(true).checkError, null);
  assert.match(render(true).restartRecheckError, /重启后复检屏幕录制失败：ipc down/);
  assert.match(markup(render(true)), /重启后复检屏幕录制失败：ipc down/);
  render(true).dismissRestartRecheck();
  assert.equal(render(true).restartRecheckError, null);
});

test('普通启动不显示重启复检结果', async t => {
  const { render } = await setup(t, { enabled: false, commands: { permission_recheck: () => 'granted' } });
  assert.equal(render().restartRecheck, null);
});

test('完全磁盘访问已授权时，重新检测文件夹会刷新整页', async t => {
  const { render, calls } = await setup(t, { status: { fullDiskAccess: 'granted', desktop: 'granted' } });
  await render().recheck('desktop');
  assert.deepEqual(calls.map(([command]) => command), ['permissions_status', 'permissions_status']);
});

test('屏幕录制已授权时仅查看系统设置不提示重启', async t => {
  const { render, focus } = await setup(t, {
    status: { screenCapture: 'granted' },
    commands: { permission_open_settings: () => undefined },
  });
  await render().openSettings('screenCapture');
  await focus();
  assert.equal(render().screenCaptureRestart, null);
  assert.doesNotMatch(markup(render()), /重启 Bento 生效/);
});
