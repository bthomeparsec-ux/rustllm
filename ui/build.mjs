import esbuild from "esbuild";
import { mkdirSync, writeFileSync } from "node:fs";

const out = "../crates/litellm-proxy/src/ui-assets";
mkdirSync(out, { recursive: true });

const opts = {
  bundle: true,
  minify: true,
  target: ["es2022"],
  legalComments: "none",
};

await esbuild.build({ ...opts, entryPoints: ["src/main.ts"], outfile: `${out}/app.js` });
await esbuild.build({ ...opts, entryPoints: ["src/styles.css"], outfile: `${out}/app.css`, loader: { ".css": "css" } });

writeFileSync(`${out}/BUILD_INFO.txt`, `built at ${new Date().toISOString()}\n`);
console.log("built ->", out);
