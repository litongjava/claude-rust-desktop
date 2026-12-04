ALTER TABLE deepseek_code_sa_tasks ADD COLUMN tester_session_id TEXT;
ALTER TABLE deepseek_code_sa_tasks ADD COLUMN tester_agent_status TEXT NOT NULL DEFAULT 'IDLE';

CREATE TRIGGER sa_bind_tester AFTER UPDATE OF tester_session_id ON deepseek_code_sa_tasks
WHEN NEW.tester_session_id IS NOT OLD.tester_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='tester';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'tester',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.tester_session_id;
END;
