export function rng(seed) {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const FIRST = ["Ana", "Bruno", "Chiara", "Dmitri", "Elif", "Farah", "Gabriel", "Hana", "Ibrahim", "Jun", "Kofi", "Lucia", "Mateo", "Nadia", "Omar", "Priya", "Quinn", "Rosa", "Sven", "Tomas", "Uma", "Viktor", "Wen", "Yara", "Zoe"];
const LAST = ["Abara", "Bianchi", "Castillo", "Dahl", "Eze", "Fontaine", "Garcia", "Haddad", "Ito", "Jensen", "Kowalski", "Lind", "Moreau", "Novak", "Okafor", "Petrov", "Quispe", "Rossi", "Sato", "Tanaka", "Ueda", "Varga", "Walsh", "Xu", "Yilmaz", "Zuniga"];
const COUNTRIES = ["Chile", "Nigeria", "Japan", "Poland", "Italy", "Canada", "India", "Mexico", "Sweden", "Egypt", "Brazil", "Korea"];
const ADJ = ["Quiet", "Hollow", "Northern", "Paper", "Salt", "Burning", "Lost", "Patient", "Glass", "Second", "Winter", "Distant", "Small", "Iron", "Last", "Open", "Crooked", "Golden"];
const NOUN = ["River", "Orchard", "Lantern", "Harbor", "Map", "Garden", "Machine", "Letters", "Season", "Bridge", "Library", "Tunnel", "Island", "Clockmaker", "Field", "Archive", "Signal", "House"];

const q = (s) => `'${s.replace(/'/g, "''")}'`;

export function seedSql({ loansOnly = false } = {}) {
  const r = rng(2026);
  const pick = (xs) => xs[Math.floor(r() * xs.length)];
  const table = "CREATE TABLE loans (id INTEGER PRIMARY KEY, book_id INTEGER, member TEXT, day INTEGER)";
  const out = loansOnly ? [table] : [
    "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, country TEXT)",
    "CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT NOT NULL, author_id INTEGER, year INTEGER, pages INTEGER)",
    table,
    "CREATE INDEX books_author ON books(author_id)",
    "CREATE INDEX loans_book ON loans(book_id)",
  ];
  const batch = (table, rows) => {
    for (let i = 0; i < rows.length; i += 400) out.push(`INSERT INTO ${table} VALUES ${rows.slice(i, i + 400).join(",")}`);
  };
  // Always advance the seeded generator through authors and books so both
  // fixtures insert byte-for-byte identical loan rows in the same order.
  const authors = [];
  for (let i = 1; i <= 300; i++) authors.push(`(${i}, ${q(`${pick(FIRST)} ${pick(LAST)}`)}, ${q(pick(COUNTRIES))})`);
  if (!loansOnly) batch("authors", authors);
  const books = [];
  for (let i = 1; i <= 4000; i++) {
    const title = `${r() < 0.5 ? "The " : ""}${pick(ADJ)} ${pick(NOUN)}`;
    books.push(`(${i}, ${q(title)}, ${1 + Math.floor(r() * 300)}, ${1890 + Math.floor(r() * 135)}, ${80 + Math.floor(r() * 700)})`);
  }
  if (!loansOnly) batch("books", books);
  const loans = [];
  for (let i = 1; i <= 25000; i++) {
    const m = String(1 + Math.floor(r() * 900)).padStart(4, "0");
    loans.push(`(${i}, ${1 + Math.floor(r() * 4000)}, 'member ${m}', ${1 + Math.floor(r() * 730)})`);
  }
  batch("loans", loans);
  return out;
}
