import type { SceneHandle } from "./load";
import type { SceneRobot } from "./scene";
import type { SceneEvent } from "./types";

/** The model requests owned by one Scene wrapper, not the renderer's queue. */
export class RobotRequests {
  private asked = new Map<string, { key: string }>();
  private wasRetired: (request: Promise<void>) => boolean;
  private wasRefused: (request: Promise<void>) => boolean;
  private onError?: (error: unknown) => void;
  private onEvent?: (event: SceneEvent) => void;

  constructor(
    wasRetired: (request: Promise<void>) => boolean,
    wasRefused: (request: Promise<void>) => boolean,
  ) {
    this.wasRetired = wasRetired;
    this.wasRefused = wasRefused;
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
    onEvent?: (event: SceneEvent) => void,
  ): void {
    this.onError = onError;
    this.onEvent = onEvent;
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
        const current = () =>
          this.asked.get(id) === request &&
          owns() &&
          !this.wasRetired(pending);
        if (!current()) return;
        try {
          if (this.wasRefused(pending)) {
            const issues = (error as { issues?: unknown } | null)?.issues;
            // This never enters native dispatch, whose FIFO contains only
            // admitted requests. A previous load may still be queued here.
            this.onEvent?.({
              type: "loadFailed",
              instance: id,
              key: request.key,
              reason: "failed",
              error: error instanceof Error ? error.message : String(error),
              issues: Array.isArray(issues) ? issues : [],
            });
          }
        } catch (observerError) {
          console.error(observerError);
        } finally {
          // A callback can retire this owner, just as a native event can.
          if (current()) {
            if (this.onError) this.onError(error);
            else console.error(error);
          }
        }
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
