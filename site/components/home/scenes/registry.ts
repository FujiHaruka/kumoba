import { anywhere } from "./anywhere";
import { boundary } from "./boundary";
import { desktop } from "./desktop";
import { fanout } from "./fanout";
import type { Scene } from "./iso";
import { lattice } from "./lattice";
import { strata } from "./strata";
import { timeline } from "./timeline";

export const scenes = { lattice, strata, fanout, boundary, timeline, desktop, anywhere } satisfies Record<string, Scene>;

export type SceneName = keyof typeof scenes;
