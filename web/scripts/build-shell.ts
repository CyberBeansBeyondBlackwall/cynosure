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

// Publish a separate, data-free entry with the same compiled UI. It is not
// in the browser worker's precache manifest, even though the code is shared.
const html = (await Bun.file("dist/index.html").text())
  .replaceAll('="./', '="/telegram/')
  .replace(
    "</title>",
    '</title>\n    <meta name="referrer" content="same-origin">\n    <script id="telegram-sdk" async src="https://telegram.org/js/telegram-web-app.js"></script>',
  );
await Bun.write("dist/telegram/index.html", html);
for (const file of files) {
  if (file === "index.html") continue;
  const asset = Bun.file(`dist/${file}`);
  await Bun.write(
    `dist/telegram/${file}`,
    file.endsWith(".css")
      ? (await asset.text()).replaceAll("url(/fonts/", "url(/telegram/fonts/")
      : asset,
  );
}
