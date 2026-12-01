import { createServer as createHttpServer } from "node:http";
import { createServer } from "vite";
const vite = await createServer({
  server: { middlewareMode: true, hmr: false },
});
const server = createHttpServer(vite.middlewares);
server.listen(0, "127.0.0.1", () => {
  console.log(`SCENE_URL=http://127.0.0.1:${server.address().port}`);
});
