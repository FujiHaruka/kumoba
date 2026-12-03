"use client";

import { useEffect } from "react";
import { startScenes } from "./scenes/motion";

export function SceneMotion() {
  useEffect(() => startScenes(), []);
  return null;
}
