import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { WINDOW_SIZE_TIERS, describeWindowSizeTier, isWindowSizeTier, windowSizeShortcut } from '../src/lib/windowSize.ts';

const key = (code, extra = {}) => ({ metaKey: true, ctrlKey: true, altKey: false, shiftKey: false, code, key: code.replace('Digit', ''), ...extra });

test('⌃⌘1-3 pick the three window size tiers', () => {
  assert.equal(windowSizeShortcut(key('Digit1')), 'standard');
  assert.equal(windowSizeShortcut(key('Digit2')), 'large');
  assert.equal(windowSizeShortcut(key('Digit3')), 'largest');
  assert.equal(windowSizeShortcut(key('Digit4')), null);
});

test('window size shortcuts never steal ⌘1-9, ⌃1-3 or shifted / optioned digits', () => {
  assert.equal(windowSizeShortcut(key('Digit1', { ctrlKey: false })), null);
  assert.equal(windowSizeShortcut(key('Digit1', { metaKey: false })), null);
  assert.equal(windowSizeShortcut(key('Digit1', { shiftKey: true, key: '!' })), null);
  assert.equal(windowSizeShortcut(key('Digit2', { altKey: true })), null);
  // Layouts where the physical code is unavailable still match the digit key.
  assert.equal(windowSizeShortcut({ metaKey: true, ctrlKey: true, altKey: false, shiftKey: false, code: '', key: '2' }), 'large');
});

test('tier names match the Rust settings values and the menu accelerators', () => {
  assert.deepEqual(WINDOW_SIZE_TIERS.map(item => item.value), ['standard', 'large', 'largest']);
  assert.ok(isWindowSizeTier('largest'));
  assert.ok(!isWindowSizeTier('huge'));
  const rust = readFileSync(new URL('../src-tauri/src/window_size/tiers.rs', import.meta.url), 'utf8');
  for (const { value, label } of WINDOW_SIZE_TIERS) {
    assert.ok(rust.includes(`"${value}" => Some(`), value);
    assert.ok(rust.includes(`=> "${label}"`), label);
  }
  const glue = readFileSync(new URL('../src-tauri/src/window_size.rs', import.meta.url), 'utf8');
  for (const digit of [1, 2, 3]) assert.ok(glue.includes(`"Ctrl+Cmd+${digit}"`));
});

test('collapsed tiers explain themselves instead of showing a duplicate size', () => {
  assert.equal(describeWindowSizeTier({ tier: 'large', label: '较大', width: 1155, height: 749, available: true }), '1155 × 749');
  assert.match(describeWindowSizeTier({ tier: 'largest', label: '最大', width: 850, height: 600, available: false }), /放不下/);
  assert.equal(describeWindowSizeTier(undefined), undefined);
});

test('README documents the new shortcuts', () => {
  const readme = readFileSync(new URL('../README.md', import.meta.url), 'utf8');
  assert.match(readme, /Ctrl\+Cmd\+1 \/ 2 \/ 3/);
});
