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
  db.setLimits(10000, 1500);
  const loaded = db.exec(setup);
  if (!loaded.ok) throw Error(loaded.error);
  const earlier = db.schema().walFrames;
  const result = db.plug(addition, phase, seed);
  if (!result.ok) throw Error(result.error);
  if (result.acked !== (phase === 1)) throw Error("Unexpected COMMIT acknowledgement.");
  const actual = read(db);
  const outcome = verifyRecovery(result, actual);
  const trial = { ...result, outcome, before: baseline.length, after: actual.length, earlier, seed };
  if (result.acked) return { ...trial, retries: null, trace: [] };
  const fresh = retry(db, actual, false);
  const stable = retry(db, actual, true);
  // Pair only this known immutable batch with its rekeyed copy. Equal
  // member/day values alone are not a reliable identity for arbitrary loans.
  const recovered = new Map(actual.map(row => [row[0], row]));
  const trace = rows.slice(baseline.length).map(([id], i) => {
    const replacement = rekeyed[i][0];
    const [, member, day] = stable.records.get(id);
    return {
      id, member, day,
      recovered: recovered.has(id) ? [id] : [],
      fresh: [id, replacement].filter(key => fresh.records.has(key)),
      stable: [id, replacement].filter(key => stable.records.has(key)),
    };
  });
  return { ...trial, retries: { fresh: fresh.summary, stable: stable.summary }, trace };
}

// Reuse the exact recovered database for both experiments. An INSERT with
// fresh IDs can succeed even when the same logical batch is already present.
const rekeyed = rows.slice(400).map(([id, member, day]) => [id + 400, member, day]);

function execute(db, sql) {
  const result = db.exec(sql);
  if (!result.ok) throw Error(result.error);
}

function retry(db, original, reuse) {
  execute(db, "BEGIN");
  try {
    const result = db.exec(reuse ? addition : insert(rekeyed));
    const conflict = !result.ok && result.error === "UNIQUE constraint failed: loans.id";
    if (!result.ok && !(reuse && conflict)) throw Error(result.error);
    const actual = read(db);
    // A duplicate key alone is not proof of a previous successful request.
    // Check every field, including any rows after the first conflicting ID.
    const expected = reuse ? rows : original.concat(rekeyed);
    if (JSON.stringify(actual) !== JSON.stringify(expected) ||
        conflict !== (reuse && original.length === rows.length)) {
      throw Error("The retried batch did not match the original loans.");
    }
    return {
      summary: { count: actual.length, conflict, duplicates: actual.length - rows.length },
      records: new Map(actual.map(row => [row[0], row])),
    };
  } finally {
    execute(db, "ROLLBACK");
    if (JSON.stringify(read(db)) !== JSON.stringify(original)) {
      throw Error("The retry changed the recovered database.");
    }
  }
}

export const patternCount = 24;
function validSeed(seed) {
  return Number.isInteger(seed) && seed >= 1 && seed <= patternCount;
}

export async function recoveryPair(bytes, seed) {
  if (!validSeed(seed)) throw Error("Invalid disk pattern");
  return Promise.all([0, 1].map(phase => runRecovery(bytes, phase, seed)));
}

// A link runs one pair only, never the full sweep or arbitrary SQL.
export function linkedCut(url) {
  const cuts = url.searchParams.getAll("cut");
  if (url.hash !== "#plug" || cuts.length !== 1) return null;
  const match = /^([1-9][0-9]?)-(fresh|stable|after)$/.exec(cuts[0]);
  if (!match || !validSeed(Number(match[1]))) return null;
  return { seed: Number(match[1]), view: match[2] };
}

export function cutURL(base, seed, view) {
  if (!validSeed(seed) || !["fresh", "stable", "after"].includes(view)) {
    throw Error("Invalid recovery example");
  }
  return new URL(`?cut=${seed}-${view}#plug`, base).href;
}
