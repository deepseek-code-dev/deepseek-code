import { useChatStore } from './useChatStore';
import { useGeneralSettingsStore } from './useGeneralSettingsStore';
import { useWorkspaceModeStore } from './useWorkspaceModeStore';

/** The permission mode of a new code chat; the other workspace modes do not show
 *  one, so they leave it to the host. `chosen` is for a chat sent from the start
 *  screen, where the user sees the mode. Anywhere else the box shows the mode of
 *  the open conversation, which must not pass to a new one: use the default. */
export function newChatPermission(chosen: boolean): { permission_mode?: string } {
  if (useWorkspaceModeStore.getState().mode !== 'code') return {};
  return { permission_mode: chosen ? useChatStore.getState().permissionMode : useGeneralSettingsStore.getState().defaultPermissionMode };
}
