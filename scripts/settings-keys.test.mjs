import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const rust = readFileSync(new URL('../src-tauri/src/settings.rs', import.meta.url), 'utf8');
const dialog = readFileSync(new URL('../src/components/SettingsDialog.tsx', import.meta.url), 'utf8');

/** `const NAME: &str = "key";` in settings.rs, key -> NAME. */
const constants = new Map([...rust.matchAll(/const (\w+): &str = "([^"]+)";/gu)].map(match => [match[2], match[1]]));
/** The constants accepted by `set` as on/off switches. */
const switchArm = rust.match(/\n\s*((?:\w+ \| )*\w+) => \{\n\s*let enabled = value\.as_bool\(\)/u);

test('every switch in the settings dialog is accepted by the backend (no 「未知设置」)', () => {
  assert.ok(switchArm, 'the boolean arm of settings::set was not found');
  const accepted = new Set(switchArm[1].split(' | '));
  const features = [...dialog.matchAll(/feature="([^"]+)"/gu)].map(match => match[1]);
  assert.ok(features.includes('pet.top.enabled') && features.includes('pet.corner.enabled'));
  for (const key of features) {
    const name = constants.get(key);
    assert.ok(name, `${key} has no constant in settings.rs`);
    assert.ok(accepted.has(name), `${key} (${name}) is not accepted by settings::set`);
  }
});
