import { expect, it } from 'vitest';
import en from './en.json';
import zh from './zh.json';
import zhTW from './zh-TW.json';

const translations = import.meta.glob<typeof en>(['./*.json', '!./languages.json'], { eager: true, import: 'default' });

it.each(Object.entries(translations))('%s names the explicit rules that still apply in bypass mode', (_, locale) => {
  expect(locale.permissionMode.bypassBody).toMatch(/\bdeny\b/);
  expect(locale.permissionMode.bypassBody).toMatch(/\bask\b/);
  expect(locale.permissionMode.bypassBody).toContain('HTTP');
  expect(locale.permissionMode.bypassBody).toContain('Browser');
  expect(locale.permissionMode.bypass_permissions_desc).toMatch(/\bdeny\b/);
});

it('limits classification to some calls and explains the plan file and command exceptions', () => {
  for (const { permissionMode: mode } of [zh, zhTW]) {
    expect(mode.auto_desc).toMatch(/部分.*分[类類]器/);
    expect(mode.plan_mode_desc).toMatch(/指定.*[计計][划畫].*(命令|指令)/);
  }
  expect(en.permissionMode.auto_desc).toMatch(/some.*classifier/i);
  expect(en.permissionMode.plan_mode_desc).toMatch(/plan file.*commands/i);
});
