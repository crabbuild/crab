-- Populate this narrow projection in bounded steps. Creating indexes directly
-- on a populated discussion_index would scan every issue in one writer turn.
CREATE TABLE IF NOT EXISTS discussion_issue_order (
    number INTEGER PRIMARY KEY REFERENCES repository_issues(number) ON DELETE CASCADE,
    state INTEGER NOT NULL CHECK(state IN (0,1)),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS discussion_issue_created ON discussion_issue_order(state, created_at_ms, number);
CREATE INDEX IF NOT EXISTS discussion_issue_updated ON discussion_issue_order(state, updated_at_ms, number);

CREATE TABLE IF NOT EXISTS discussion_issue_totals (
    state INTEGER PRIMARY KEY CHECK(state IN (0,1)),
    total INTEGER NOT NULL CHECK(total >= 0)
) STRICT;
INSERT INTO discussion_issue_totals VALUES (0,0),(1,0) ON CONFLICT DO NOTHING;
CREATE TRIGGER IF NOT EXISTS discussion_issue_total_insert AFTER INSERT ON discussion_issue_order BEGIN
    UPDATE discussion_issue_totals SET total=total+1 WHERE state=NEW.state;
END;
CREATE TRIGGER IF NOT EXISTS discussion_issue_total_delete AFTER DELETE ON discussion_issue_order BEGIN
    UPDATE discussion_issue_totals SET total=total-1 WHERE state=OLD.state;
END;
CREATE TRIGGER IF NOT EXISTS discussion_issue_total_move AFTER UPDATE OF state ON discussion_issue_order
WHEN NEW.state != OLD.state BEGIN
    UPDATE discussion_issue_totals SET total=total-1 WHERE state=OLD.state;
    UPDATE discussion_issue_totals SET total=total+1 WHERE state=NEW.state;
END;

CREATE TRIGGER IF NOT EXISTS discussion_issue_order_insert AFTER INSERT ON repository_issues BEGIN
    INSERT INTO discussion_issue_order VALUES (NEW.number, NEW.state, NEW.created_at_ms, NEW.updated_at_ms);
END;
CREATE TRIGGER IF NOT EXISTS discussion_issue_order_update AFTER UPDATE OF state, updated_at_ms ON repository_issues
WHEN NEW.state != OLD.state OR NEW.updated_at_ms != OLD.updated_at_ms BEGIN
    UPDATE discussion_issue_order SET state=NEW.state, updated_at_ms=NEW.updated_at_ms WHERE number=NEW.number;
END;
