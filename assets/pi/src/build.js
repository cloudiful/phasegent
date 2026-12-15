await Bun.build({
  entrypoints: ["assets/pi/src/index.js"],
  outdir: "assets/pi",
  naming: "phasegent.js",
  target: "node",
  external: ["@earendil-works/pi-coding-agent"],
  format: "esm",
  banner: "// phasegent:managed",
  minify: { whitespace: true },
});
