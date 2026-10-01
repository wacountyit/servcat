-- Leaves any files already written under UPLOADS_DIR/intake/ on disk;
-- remove that directory by hand after reverting if they should go too.
DROP TABLE intake_uploads;
