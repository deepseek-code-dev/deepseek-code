---
name: vault-panel-cursor
description: Vault accepts typed input but the cursor stays at column zero and the mask stops changing after the first character.
---

## Symptom

After selecting M in `/vault`, typing one character displayed eight dots. The remaining characters were accepted, but the cursor stayed on the M of `Master password:`. A test that only pasted a password and waited for confirmation missed the problem.

## Cause

`Panel::next` passed column zero to `Screen::draw` on every frame. The fixed mask used for existing credentials also applied to live input. With the same row text and cursor, `Screen::draw` correctly skipped subsequent repaints.

## Fix

Use one dot per character being edited. Pass the cursor column after the label and dots, bounded by the visible row's terminal cell width. Keep a fixed mask for saved and unfocused credentials. Measure public inputs in terminal cells, not UTF-8 bytes.

## Verification

`cargo test --locked -p deepseek-code-cli --bin dcl vault` passed. On macOS, `python ../dev-support/deepseek-code/vault-20261215/verify_vault_cursor.py /usr/local/bin/dcl` failed at column zero before the fix and passed afterward. The tmux check waits for the synchronized frame to finish before reading the cursor and row. With the selection marker and aligned password labels, the first character advanced the zero-based column from 20 to 21 in both rows. `python ../dev-support/deepseek-code/vault-20261215/verify_vault_narrow.py "$PWD/target/release/dcl"` verified that a 24-column terminal could save a Cloudflare credential and unlock it after restarting with the full password.
