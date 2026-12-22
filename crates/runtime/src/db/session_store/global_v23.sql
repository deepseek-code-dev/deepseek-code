CREATE TABLE IF NOT EXISTS deepseek_code_conversation_folders (
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES deepseek_code_projects(id) ON DELETE CASCADE,
    path TEXT NOT NULL, PRIMARY KEY(conversation_id, path)
);
CREATE TABLE IF NOT EXISTS deepseek_code_conversation_trust (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES deepseek_code_projects(id) ON DELETE CASCADE,
    saved_folders TEXT NOT NULL, approved_paths TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_conversation_trust_project ON deepseek_code_conversation_trust(project_id);
CREATE TRIGGER IF NOT EXISTS revoke_folder_consent AFTER DELETE ON deepseek_code_project_folders BEGIN
    DELETE FROM deepseek_code_conversation_trust WHERE project_id=OLD.project_id;
END;
CREATE TRIGGER IF NOT EXISTS revoke_changed_consent AFTER UPDATE ON deepseek_code_project_folders BEGIN
    DELETE FROM deepseek_code_conversation_trust WHERE project_id=OLD.project_id;
END;
CREATE TRIGGER IF NOT EXISTS clear_session_folders AFTER UPDATE OF project_id ON deepseek_code_conversations
WHEN NEW.project_id IS NOT OLD.project_id BEGIN
    DELETE FROM deepseek_code_conversation_folders WHERE conversation_id=NEW.id;
    DELETE FROM deepseek_code_conversation_trust WHERE conversation_id=NEW.id;
END;
