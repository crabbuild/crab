-- Existing installations have triggers that queue the entire issue for
-- reindexing. Comment text has its own projection and independent FTS work.
DROP TRIGGER IF EXISTS discussion_issue_comment_insert;
DROP TRIGGER IF EXISTS discussion_issue_comment_update;
DROP TRIGGER IF EXISTS discussion_issue_comment_delete;

CREATE TRIGGER discussion_issue_comment_insert AFTER INSERT ON repository_issue_comments BEGIN
    UPDATE discussion_index SET comments=comments+1 WHERE kind=0 AND number=NEW.issue_number;
    UPDATE discussion_index_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER discussion_issue_comment_update AFTER UPDATE ON repository_issue_comments BEGIN
    UPDATE discussion_index_revision SET revision=revision+1 WHERE singleton=1;
END;
CREATE TRIGGER discussion_issue_comment_delete AFTER DELETE ON repository_issue_comments
WHEN EXISTS (SELECT 1 FROM repository_issues WHERE number=OLD.issue_number) BEGIN
    UPDATE discussion_index SET comments=comments-1 WHERE kind=0 AND number=OLD.issue_number;
    UPDATE discussion_index_revision SET revision=revision+1 WHERE singleton=1;
END;
