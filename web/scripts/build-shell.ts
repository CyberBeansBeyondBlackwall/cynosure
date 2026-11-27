// Version the worker with exactly the public files emitted by the web build.
const files = Array.from(
  new Bun.Glob("**/*.{html,js,css,svg,woff2}").scanSync("dist"),
).sort();
const digest = new Bun.CryptoHasher("sha256");
for (const file of files) {
  digest.update(file);
  digest.update(await Bun.file(`dist/${file}`).arrayBuffer());
}
const manifest = Object.fromEntries(
  files.map((file) => [`/${file}`, Bun.file(file).type.split(";")[0]]),
);
await Bun.write(
  "dist/offline-worker.js",
  `const version = ${JSON.stringify(digest.digest("hex"))};\nconst assets = ${JSON.stringify(manifest)};\n${await Bun.file("scripts/offline-worker.js").text()}`,
);
