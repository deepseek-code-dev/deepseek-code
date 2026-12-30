---
name: cua-x11-popup-menu
description: A GTK menu grabs input but listWindows and the parent screenshot do not show it.
---

## Symptom
After opening a GTK menu, the panel's screenshot omits the popup and ordinary XTEST actions fail the grab probes.

## Cause
Override-redirect popups are root children outside the window manager's client list. The menu can grab both input devices without becoming the active managed window. X does not identify the grab owner.

## Fix
Enumerate visible override-redirect menu types (including Chrome's MENU) separately with XRes process IDs. Revalidate the topmost menu under a server grab and hit-test before sending one click, scroll or a navigation key. Never grant that exception to typing or Vault. A visible COMBO alone does not indicate a grab: keep checking the ordinary target's focus and probing the device. Read the menu's own Composite pixmap, including narrow submenus.

## Verification
`platform::linux::x11::menus::gtk_menu_input` runs in a new blank Xvfb. A real GTK3 application acknowledges a screenshot-coordinate click and keyboard selection in a submenu. The test also rejects covered points, another app, a lower menu, a spoofed PID, a password manager and secret input. A focused window receives a key with an ungrabbed COMBO visible; an independent grab blocks ordinary and secret input. Chrome 155's context menu showed MENU, IsViewable and Override Redirect yes with xprop and xwininfo.
