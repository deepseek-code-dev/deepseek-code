import { useEffect } from 'react';
import { getProjects } from '../../api';
import { useProjectStore } from '../../stores/useProjectStore';
import { useWorkspaceModeStore } from '../../stores/useWorkspaceModeStore';

export function useLastCodeProject(activeConversationId: string | null) {
  const mode = useWorkspaceModeStore(s => s.mode);
  const lastProjectId = useWorkspaceModeStore(s => s.lastCodeProjectId);
  const pendingProjectId = useProjectStore(s => s.pendingProjectId);

  useEffect(() => {
    if (mode !== 'code' || activeConversationId || pendingProjectId) return;
    let cancelled = false;
    getProjects().then(projects => {
      if (cancelled || useProjectStore.getState().pendingProjectId) return;
      const usable = projects.filter(p => !p.is_archived);
      // With nothing remembered, the only project there is needs no choice.
      const project = lastProjectId ? usable.find(p => p.id === lastProjectId) : usable.length === 1 ? usable[0] : undefined;
      if (project) {
        // Selecting a default does not grant folder trust; sending still checks it.
        useProjectStore.getState().setPendingProjectId(project.id);
      } else if (lastProjectId) {
        useWorkspaceModeStore.getState().setLastCodeProjectId(null);
      }
    }).catch(() => { /* Keep the preference if the backend is temporarily unavailable. */ });
    return () => { cancelled = true; };
  }, [mode, activeConversationId, pendingProjectId, lastProjectId]);
}
