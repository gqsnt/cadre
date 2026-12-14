-- Cross-row constraints and append-only history supplement Toasty's column definitions.
ALTER TABLE memberships
    ADD FOREIGN KEY (org) REFERENCES organizations,
    ADD FOREIGN KEY ("user") REFERENCES accounts;
-- #[toasty::breakpoint]
ALTER TABLE projects ADD FOREIGN KEY (org) REFERENCES organizations;
-- #[toasty::breakpoint]
ALTER TABLE assignments
    ADD FOREIGN KEY (project) REFERENCES projects,
    ADD FOREIGN KEY ("user") REFERENCES accounts,
    ADD CHECK (role IN ('admin','author','manager','reviewer','revoked'));
-- #[toasty::breakpoint]
ALTER TABLE environments
    ADD FOREIGN KEY (project) REFERENCES projects,
    ADD CHECK (name IN ('production','staging'));
-- #[toasty::breakpoint]
ALTER TABLE releases
    ADD FOREIGN KEY (project, author) REFERENCES assignments (project, "user"),
    ADD UNIQUE (project, id),
    ADD CHECK (status IN ('draft','review','scheduled','cancelled','blocked','published'));
-- #[toasty::breakpoint]
ALTER TABLE revisions
    ADD FOREIGN KEY (release) REFERENCES releases,
    ADD UNIQUE (release, id),
    ADD CHECK (target IN ('production','staging'));
-- #[toasty::breakpoint]
ALTER TABLE releases ADD FOREIGN KEY (id, revision) REFERENCES revisions (release, number)
    DEFERRABLE INITIALLY DEFERRED;
-- #[toasty::breakpoint]
ALTER TABLE reviews
    ADD FOREIGN KEY (revision) REFERENCES revisions,
    ADD FOREIGN KEY (reviewer) REFERENCES accounts,
    ADD CHECK (verdict IN ('approve','changes'));
-- #[toasty::breakpoint]
ALTER TABLE observations
    ADD FOREIGN KEY (project) REFERENCES projects,
    ADD CHECK (result IN ('running','success','failure'));
-- #[toasty::breakpoint]
ALTER TABLE intents
    ADD FOREIGN KEY (project, release) REFERENCES releases (project, id),
    ADD FOREIGN KEY (release, revision) REFERENCES revisions (release, id),
    ADD FOREIGN KEY (project, manager) REFERENCES assignments (project, "user"),
    ADD CHECK (state IN ('pending','superseded','blocked','published'));
-- #[toasty::breakpoint]
CREATE UNIQUE INDEX one_pending_intent ON intents (release) WHERE state = 'pending';
-- #[toasty::breakpoint]
CREATE INDEX due_intents ON intents (wake) WHERE state = 'pending';
-- #[toasty::breakpoint]
ALTER TABLE publications
    ADD FOREIGN KEY (project, release) REFERENCES releases (project, id),
    ADD FOREIGN KEY (release, revision) REFERENCES revisions (release, id),
    ADD FOREIGN KEY (project, target) REFERENCES environments (project, name),
    ADD UNIQUE (project, id);
-- #[toasty::breakpoint]
ALTER TABLE notices
    ADD FOREIGN KEY (project, publication) REFERENCES publications (project, id),
    ADD CHECK (state IN ('queued','failed','delivered'));
-- #[toasty::breakpoint]
ALTER TABLE audits
    ADD FOREIGN KEY (release) REFERENCES releases,
    ADD FOREIGN KEY (actor) REFERENCES accounts;
-- #[toasty::breakpoint]
CREATE FUNCTION forge_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'Forge history is immutable';
END
$$;
-- #[toasty::breakpoint]
CREATE TRIGGER revision_immutable BEFORE UPDATE OR DELETE ON revisions
    FOR EACH ROW EXECUTE FUNCTION forge_immutable();
-- #[toasty::breakpoint]
CREATE TRIGGER output_immutable BEFORE UPDATE OR DELETE ON publications
    FOR EACH ROW EXECUTE FUNCTION forge_immutable();
-- #[toasty::breakpoint]
CREATE TRIGGER audit_immutable BEFORE UPDATE OR DELETE ON audits
    FOR EACH ROW EXECUTE FUNCTION forge_immutable();
