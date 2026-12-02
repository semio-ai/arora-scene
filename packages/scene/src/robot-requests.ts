import type { SceneHandle } from "./load";
import type { SceneRobot } from "./scene";

/** The model requests owned by one Scene wrapper, not the renderer's queue. */
export class RobotRequests {
  private asked = new Map<string, { key: string }>();
  private wasRetired: (request: Promise<void>) => boolean;

  constructor(wasRetired: (request: Promise<void>) => boolean) {
    this.wasRetired = wasRetired;
  }

  /** Retire callbacks when their wrapper stops showing the scene. */
  retire(): void {
    this.asked.clear();
  }

  sync(
    scene: SceneHandle,
    robots: Record<string, SceneRobot> | undefined,
    owns: () => boolean,
    onError?: (error: unknown) => void,
  ): void {
    if (!owns()) return;
    const wanted = robots ?? {};
    for (const [id, robot] of Object.entries(wanted)) {
      if (this.asked.get(id)?.key === robot.key) continue;
      const request = { key: robot.key };
      // Replacement transfers ownership before the former promise can reject.
      this.asked.set(id, request);
      const pending = scene.load(id, robot.glb, {
        key: robot.key,
        pose: robot.pose,
        repair: robot.repair,
      });
      pending.catch((error: unknown) => {
        if (
          this.asked.get(id) !== request ||
          !owns() ||
          this.wasRetired(pending)
        ) return;
        if (onError) onError(error);
        else console.error(error);
      });
    }
    const stale = new Set(this.asked.keys());
    if (robots)
      for (const id of [...scene.robots.keys(), ...scene.loading]) stale.add(id);
    for (const id of stale) {
      if (Object.hasOwn(wanted, id)) continue;
      // An unload rejects immediately; it no longer owns a model-error callback.
      this.asked.delete(id);
      scene.unload(id);
    }
  }
}
