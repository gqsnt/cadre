CREATE TYPE operation_state AS ENUM ('pending', 'applied', 'suppressed');
-- #[toasty::breakpoint]
ALTER TABLE operations RENAME COLUMN applied TO state;
-- #[toasty::breakpoint]
ALTER TABLE operations ALTER COLUMN state TYPE operation_state USING
    (CASE WHEN state THEN 'applied' ELSE 'pending' END)::operation_state;
