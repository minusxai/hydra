CREATE TABLE IF NOT EXISTS fleet (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS history(
  seq INTEGER PRIMARY KEY, kind TEXT NOT NULL, id TEXT NOT NULL, name TEXT, status TEXT,
  device TEXT, key TEXT, repo TEXT, workflow TEXT, created INTEGER, started INTEGER, ended INTEGER,
  executionArch TEXT, body BLOB NOT NULL, UNIQUE(kind,id));
CREATE INDEX IF NOT EXISTS history_pages ON history(kind,seq DESC);
CREATE TABLE IF NOT EXISTS transitions(
  seq INTEGER PRIMARY KEY, job TEXT NOT NULL, at INTEGER NOT NULL, body BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS job_events ON transitions(job,seq);
CREATE TABLE IF NOT EXISTS measurements(
  seq INTEGER PRIMARY KEY, kind TEXT NOT NULL, id TEXT NOT NULL, body BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS series ON measurements(kind,id,seq DESC);
CREATE TABLE IF NOT EXISTS scheduler_profiles(
  profile TEXT PRIMARY KEY,at INTEGER NOT NULL,samples INTEGER NOT NULL,
  runtime INTEGER,wait INTEGER,failures INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS scheduler_observations(
  job TEXT PRIMARY KEY,profile TEXT NOT NULL,at INTEGER NOT NULL,
  duration INTEGER NOT NULL,wait INTEGER,failed INTEGER NOT NULL,source TEXT NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS scheduler_by_profile ON scheduler_observations(profile,at,job);
