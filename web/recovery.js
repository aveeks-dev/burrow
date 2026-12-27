import { loadBurrow } from "./burrow.js";

// A small independent database keeps each trial reproducible even when the
// SQL editor has an open transaction or a different schema.
const rows = Array.from({ length: 800 }, (_, i) => [i + 1, "member " + (i % 83), (i * 17) % 365 + 1]);
function insert(batch) {
  return "INSERT INTO loans VALUES " + batch.map(([id, member, day]) => `(${id},'${member}',${day})`).join(",");
}
const baseline = rows.slice(0, 400);
const setup = [
  "BEGIN",
  "CREATE TABLE loans (id INTEGER PRIMARY KEY, member TEXT, day INTEGER)",
  "CREATE INDEX loans_member ON loans(member)",
  insert(baseline),
  "COMMIT",
].join("; ");
const addition = insert(rows.slice(400));

function read(db) {
  const result = db.exec("SELECT id, member, day FROM loans ORDER BY id");
  if (!result.ok) throw Error(result.error);
  return result.results[0].rows;
}

export function verifyRecovery(result, actual) {
  const survived = actual.length === rows.length;
  const expected = survived ? rows : baseline;
  if (!result.intact || (result.acked && !survived) || JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw Error("Recovery failed the row or tree integrity check.");
  }
  return survived ? "complete" : result.recovered.tornBytes || result.recovered.discarded ? "torn" : "lost";
}

export async function runRecovery(bytes, phase, seed) {
  const db = await loadBurrow(bytes);
  db.setLimits(10000, 1000);
  const loaded = db.exec(setup);
  if (!loaded.ok) throw Error(loaded.error);
  const earlier = db.schema().walFrames;
  const result = db.plug(addition, phase, seed);
  if (!result.ok) throw Error(result.error);
  if (result.acked !== (phase === 1)) throw Error("Unexpected COMMIT acknowledgement.");
  const actual = read(db);
  const outcome = verifyRecovery(result, actual);
  return { ...result, outcome, before: baseline.length, after: actual.length, earlier, seed };
}
