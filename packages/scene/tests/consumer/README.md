# Packed consumer regression

This isolated browser test checks the distributed package rather than a source
alias. It mounts React StrictMode, writes both a value and a pose from every
animation frame, compares four canvas captures while writes continue, and uses
real pointer input to verify overlay, control and pick delivery.

Copy this directory outside the repository (so the consumer resolves only its
installed dependencies), then in that copy:

```sh
npm install /absolute/path/to/semio-scene-0.0.0.tgz
cp /absolute/path/to/a/robot.glb fixture.glb
npm start
# In a second shell, use the ephemeral URL printed by npm start:
SCENE_URL=http://127.0.0.1:PORT npm test
# Run either check independently when diagnosing a failure:
SCENE_URL=http://127.0.0.1:PORT SCENE_SCENARIO=visual npm test
SCENE_URL=http://127.0.0.1:PORT SCENE_SCENARIO=pointer npm test
```

Supply the Reachy Mini robot GLB with declared elements (the pointer fixture
places its goal at z = 0.2 m). For another robot, place the goal inside its
opening camera view before running the pointer check. Repairs are explicitly
requested for node transforms and zero vertex colours (the Reachy Mini export
needs the latter). The test requires Chromium: `npx playwright install chromium`
if it is not already installed. `PLAYWRIGHT_MODULE` can name an existing
Playwright installation instead. The fixture and generated WASM are deliberately
not committed. No native or WASM build is performed by this harness.

The host must use the included Vite `optimizeDeps` configuration. Default Vite
prebundling relocates the wasm-bindgen JS into `.vite/deps`; its relative WASM
URL then resolves there and Vite can return HTML instead of WASM. Excluding
`@semio/scene` preserves its glue/WASM adjacency. This is a Vite development
host requirement, not a portable package-level fix; production bundlers and
WebGPU are separate validation gates.
