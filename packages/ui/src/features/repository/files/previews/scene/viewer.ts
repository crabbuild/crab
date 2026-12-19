import * as T from "three";
import { OrbitControls } from "three/addons/controls/OrbitControls.js";
import { loadGltf, type ModelSource } from "./gltf";
import type { MeshData, Scan } from "./mesh";

export function decodeMesh(
  input: ModelSource | Scan,
  signal: AbortSignal,
  {
    progress,
    status,
    preview,
  }: {
    progress?: (percent: number) => void;
    status?: (message: string) => void;
    preview?: (draft: MeshData) => void;
  },
) {
  return new Promise<MeshData>((resolve, reject) => {
    const worker = new Worker(new URL("./mesh.worker.ts", import.meta.url), {
      type: "module",
    });
    function stop() {
      worker.terminate();
      signal.removeEventListener("abort", abort);
    }
    function abort() {
      stop();
      reject(signal.reason);
    }
    signal.addEventListener("abort", abort, { once: true });
    worker.onerror = () => {
      stop();
      reject(new Error("Mesh decoder failed."));
    };
    worker.onmessage = ({
      data,
    }: MessageEvent<
      MeshData | number | string | { draft: Float32Array } | { error: string }
    >) => {
      if (typeof data === "number") return progress?.(data);
      if (typeof data === "string") return status?.(data);
      if ("draft" in data)
        return preview?.({ positions: data.draft, points: true });
      stop();
      if ("error" in data) reject(new Error(data.error));
      else resolve(data);
    };
    worker.postMessage(
      "layout" in input
        ? input
        : {
            url: input.url,
            size: input.size,
            format: input.format,
            native: input.native,
          },
    );
  });
}

function geometry(data: MeshData) {
  const shape = new T.BufferGeometry();
  if (!data.positions.every(Number.isFinite))
    throw new Error("Mesh contains invalid coordinates.");
  shape.setAttribute("position", new T.BufferAttribute(data.positions, 3));
  if (data.indices) shape.setIndex(new T.BufferAttribute(data.indices, 1));
  if (data.points)
    return new T.Points(
      shape,
      new T.PointsMaterial({
        color: 0x095095,
        size: 2,
        sizeAttenuation: false,
      }),
    );
  if (data.cad)
    shape.setAttribute(
      "color",
      new T.BufferAttribute(data.cad.colors, 3, true),
    );
  else shape.computeVertexNormals();
  return new T.Mesh(
    shape,
    new T.MeshStandardMaterial({
      vertexColors: !!data.cad,
      color: data.cad ? 0xffffff : 0x84bcec,
      flatShading: true,
      roughness: 0.64,
      side: T.DoubleSide,
    }),
  );
}

function dispose(root: T.Object3D) {
  root.traverse((node) => {
    if (node instanceof T.SkinnedMesh) node.skeleton.dispose();
    if (
      !(
        node instanceof T.Mesh ||
        node instanceof T.Points ||
        node instanceof T.Line
      )
    )
      return;
    node.geometry.dispose();
    for (const material of [node.material].flat()) {
      for (const value of Object.values(material)) {
        if (value instanceof T.Texture) {
          value.dispose();
        }
      }
      material.dispose();
    }
  });
}

export async function openScene(
  input: ModelSource,
  signal: AbortSignal,
  scanned?: MeshData,
) {
  const loaded = scanned ?? (await loadGltf(input, signal));
  const object = "object" in loaded ? loaded.object : geometry(loaded);
  const clips = "animations" in loaded ? loaded.animations : [];
  if (signal.aborted) {
    dispose(object);
    signal.throwIfAborted();
  }
  const scene = new T.Scene();
  scene.add(object);
  const materials = new Set<T.Material>();
  let triangles = 0;
  let points = 0;
  object.traverse((node) => {
    if (node instanceof T.Mesh || node instanceof T.Points) {
      const geo = node.geometry;
      const count =
        geo.index?.count ?? geo.getAttribute("position")?.count ?? 0;
      if (node instanceof T.Points) points += count;
      else triangles += Math.floor(count / 3);
      for (const material of [node.material].flat()) materials.add(material);
    }
  });
  const bounds = new T.Box3().setFromObject(object, true);
  const center = bounds.getCenter(new T.Vector3());
  const fullRadius = bounds.getSize(new T.Vector3()).length() / 2;
  let radius = fullRadius;
  if (!Number.isFinite(radius) || !radius || !(points + triangles)) {
    dispose(scene);
    throw new Error(
      "No visible geometry. Check the model dimensions and format.",
    );
  }
  let renderer: T.WebGLRenderer | undefined;
  const camera = new T.PerspectiveCamera(38, 1, radius / 1000, radius * 150);
  const controls = new OrbitControls(camera);
  controls.minDistance = radius / 50;
  controls.maxDistance = radius * 60;
  const grid = new T.GridHelper(radius * 6, 36, 0x7597b7, 0x8b9bae);
  grid.position.set(center.x, bounds.min.y - radius * 0.003, center.z);
  // Depth shading keeps overlapping point samples legible while orbiting.
  const depth = object instanceof T.Points ? new T.Fog(0x92daff) : null;
  scene.fog = depth;
  grid.material.fog = false;
  grid.material.allowOverride = false;
  grid.material.transparent = true;
  const rulerColor = new T.Color();
  const key = new T.DirectionalLight(0xfff5e8, 2.5);
  key.position.set(3, 5, 4);
  const rim = new T.DirectionalLight(0xaccfff, 2);
  rim.position.set(-3, 2, -3);
  scene.add(grid, key, rim, new T.HemisphereLight(0xf3f8ff, 0xacb7cc, 1.65));
  const clay = new T.MeshStandardMaterial({
    color: 0xd8dfe6,
    flatShading: !!scanned?.cad,
    side: T.DoubleSide,
    roughness: 0.85,
  });
  const wire = new T.MeshBasicMaterial({ wireframe: true, toneMapped: false });
  const mixer = new T.AnimationMixer(object);
  let action: T.AnimationAction | undefined;
  let raf = 0;
  let previous = 0;
  let visible = false;
  function draw(time: number) {
    raf = 0;
    if (!visible || !renderer) return;
    if (action && !action.paused) {
      mixer.update(Math.min((time - previous) / 1000, 0.1));
      previous = time;
      invalidate();
    }
    if (depth) {
      const distance = camera.position.distanceTo(center);
      depth.near = distance - radius;
      depth.far = distance + radius;
    }
    renderer.render(scene, camera);
  }
  function invalidate() {
    if (!raf && visible) raf = requestAnimationFrame(draw);
  }
  function fitDistance() {
    const half = Math.atan(
      Math.tan((camera.fov * Math.PI) / 360) * Math.min(1, camera.aspect),
    );
    return (radius * 1.06) / Math.sin(half);
  }
  function view(side = "iso") {
    const direction =
      side === "front"
        ? new T.Vector3(0, 0, 1)
        : side === "right"
          ? new T.Vector3(1, 0, 0)
          : side === "top"
            ? new T.Vector3(0, 1, 0.0001)
            : new T.Vector3(1, 0.72, 1.55);
    controls.target.copy(center);
    camera.position.copy(direction.setLength(fitDistance())).add(center);
    controls.update();
    invalidate();
  }
  function resize(canvas: HTMLCanvasElement) {
    const { clientWidth: w, clientHeight: h } = canvas;
    if (!w || !h) return;
    // Preserve relative zoom when changing orientation or entering fullscreen.
    const distance = fitDistance();
    camera.aspect = w / h;
    camera.position
      .sub(controls.target)
      .multiplyScalar(fitDistance() / distance)
      .add(controls.target);
    controls.update();
    camera.updateProjectionMatrix();
    renderer?.setSize(w, h, false);
    invalidate();
  }
  function cadTools(
    { parts, unit }: NonNullable<MeshData["cad"]>,
    mesh: T.Mesh,
  ) {
    const shape = mesh.geometry;
    const indices = shape.index!;
    const positions = shape.getAttribute("position");
    const selection = bounds.clone();
    const plane = new T.Plane();

    // Leave the floor and measurement markers intact when cutting the part.
    const surfaces = [mesh.material, clay, wire].flat();
    function clip(enabled: boolean) {
      for (const material of surfaces)
        material.clippingPlanes = enabled ? [plane] : null;
    }
    const segment = new T.BufferGeometry();
    const ends = new T.BufferAttribute(new Float32Array(6), 3);
    segment.setAttribute("position", ends);
    segment.setDrawRange(0, 0);
    const pen = {
      depthTest: false,
      depthWrite: false,
      toneMapped: false,
    };
    const line = new T.Line(segment, new T.LineBasicMaterial(pen));
    const markers = new T.Points(
      segment,
      new T.PointsMaterial({ ...pen, size: 8, sizeAttenuation: false }),
    );
    for (const item of [line, markers]) {
      item.material.color = rulerColor;
      item.material.allowOverride = false;
      item.frustumCulled = false;
      item.renderOrder = 1;
      scene.add(item);
    }
    function resetRuler() {
      segment.setDrawRange(0, 0);
      invalidate();
    }
    function measure(point: T.Vector3) {
      const next = segment.drawRange.count === 1 ? 1 : 0;
      ends.setXYZ(next, point.x, point.y, point.z);
      ends.needsUpdate = true;
      segment.setDrawRange(0, next + 1);
      invalidate();
      if (next === 0) return "Pick end point";
      const distance = point.distanceTo(
        new T.Vector3().fromBufferAttribute(ends, 0),
      );
      return (
        "≈ " +
        distance.toLocaleString(undefined, { maximumSignificantDigits: 5 }) +
        " " +
        unit
      );
    }
    function dimensions() {
      const size = selection.getSize(new T.Vector3());
      const fmt = new Intl.NumberFormat(undefined, {
        maximumSignificantDigits: 6,
      });
      return (
        [size.x, size.z, size.y].map((n) => fmt.format(n)).join(" × ") +
        " " +
        unit
      );
    }
    function isolate(index: number) {
      const part = parts[index];
      if (part) {
        const point = new T.Vector3();
        selection.makeEmpty();
        for (let i = part.start; i < part.start + part.count; i++) {
          selection.expandByPoint(
            point.fromBufferAttribute(positions, indices.getX(i)),
          );
        }
      } else selection.copy(bounds);
      const nextRadius = selection.getSize(new T.Vector3()).length() / 2;
      if (!nextRadius) return;
      shape.setDrawRange(part?.start ?? 0, part?.count ?? indices.count);
      selection.getCenter(center);
      grid.scale.setScalar(nextRadius / fullRadius);
      radius = nextRadius;
      grid.position.set(center.x, selection.min.y - radius * 0.003, center.z);
      controls.minDistance = radius / 50;
      controls.maxDistance = radius * 60;
      camera.near = radius / 1000;
      camera.far = radius * 150;
      camera.updateProjectionMatrix();
      clip(false);
      view();
      return dimensions();
    }
    function section(axis: string, percent: number) {
      // Engineering Z points up. Positive Y maps to negative viewer Z.
      const normal =
        axis === "X"
          ? new T.Vector3(-1, 0, 0)
          : axis === "Y"
            ? new T.Vector3(0, 0, 1)
            : new T.Vector3(0, -1, 0);
      const point = selection.min
        .clone()
        .lerp(selection.max, (axis === "Y" ? 100 - percent : percent) / 100);
      plane.setFromNormalAndCoplanarPoint(normal, point);
      clip(!!axis);
      invalidate();
    }
    function pick(x: number, y: number) {
      const ray = new T.Raycaster();
      ray.setFromCamera(new T.Vector2(x, y), camera);
      const hit = ray
        .intersectObject(mesh, false)
        .find(
          (item) =>
            !clay.clippingPlanes || plane.distanceToPoint(item.point) >= 0,
        );
      if (hit?.faceIndex == null) return;
      const offset = hit.faceIndex * 3;
      const index = parts.findIndex((part) => part.start + part.count > offset);
      return { point: hit.point, index };
    }
    return { parts, dimensions, isolate, section, pick, measure, resetRuler };
  }
  controls.addEventListener("change", invalidate);
  view();

  // Activity keeps the scene and camera but detaches the canvas. A renderer
  // owns GPU resources only while visible. Forcing context loss here would
  // also invalidate the same canvas when React reattaches it.
  function attach(canvas: HTMLCanvasElement) {
    const context = canvas.getContext("webgl2", {
      alpha: true,
      antialias: true,
    });
    if (!context)
      throw new Error(
        "Enable WebGL 2 to view this model, or download the original.",
      );
    renderer = new T.WebGLRenderer({
      canvas,
      context,
      alpha: true,
      antialias: true,
    });
    renderer.setPixelRatio(Math.min(devicePixelRatio, 1.75));
    renderer.toneMapping = T.ACESFilmicToneMapping;
    renderer.localClippingEnabled = !!scanned?.cad;
    controls.connect(canvas);
    function updateContrast() {
      const dark = document.documentElement.classList.contains("dark");
      grid.material.opacity = dark ? 0.4 : 0.3;
      wire.color.setHex(dark ? 0x79c4ff : 0x1764aa);
      rulerColor.setHex(dark ? 0xffab5c : 0xc64008);
      invalidate();
    }
    updateContrast();
    const theme = new MutationObserver(updateContrast);
    theme.observe(document.documentElement, { attributeFilter: ["class"] });
    const observer = new ResizeObserver(() => resize(canvas));
    observer.observe(canvas);
    const viewport = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      invalidate();
    });
    viewport.observe(canvas);
    visible = true;
    previous = performance.now();
    resize(canvas);
    return () => {
      visible = false;
      cancelAnimationFrame(raf);
      raf = 0;
      theme.disconnect();
      viewport.disconnect();
      observer.disconnect();
      controls.disconnect();
      dispose(scene);
      clay.dispose();
      wire.dispose();
      renderer?.dispose();
      renderer = undefined;
    };
  }
  return {
    attach,
    cad:
      scanned?.cad && object instanceof T.Mesh
        ? cadTools(scanned.cad, object)
        : undefined,
    triangles,
    points,
    materialCount: materials.size,
    clips,
    scan: "scan" in loaded ? loaded.scan : undefined,
    sample: "sample" in loaded ? loaded.sample : undefined,
    view,
    zoom: (closer: boolean) =>
      closer ? controls.dollyIn(0.8) : controls.dollyOut(0.8),
    rotate: (x: number, y: number) => {
      controls.rotateLeft(x);
      controls.rotateUp(y);
    },
    shade: (mode: string) => {
      scene.overrideMaterial =
        mode === "wire" ? wire : mode === "clay" ? clay : null;
      invalidate();
    },
    grid: (show: boolean) => {
      grid.visible = show;
      invalidate();
    },
    play: (index: number, play: boolean) => {
      if (action?.getClip() !== clips[index]) {
        mixer.stopAllAction();
        action = mixer.clipAction(clips[index]).reset().play();
      }
      action.paused = !play;
      previous = performance.now();
      invalidate();
    },
  };
}
