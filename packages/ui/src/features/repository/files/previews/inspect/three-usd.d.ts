// Three publishes the layer parsers without declarations. Only authored
// specs are needed here, so no textures or external references are loaded.
declare module "three/addons/loaders/usd/USDAParser.js" {
  export type Specs = {
    specsByPath: Record<
      string,
      {
        specType: number;
        fields: {
          typeName?: string;
          default?: { length?: number };
          timeSamples?: { times: number[] };
          targetPaths?: string[];
        };
      }
    >;
  };
  export class USDAParser {
    parseData(text: string): Specs;
  }
}
declare module "three/addons/loaders/usd/USDCParser.js" {
  import type { Specs } from "three/addons/loaders/usd/USDAParser.js";
  export class USDCParser {
    parseData(buffer: ArrayBuffer): Specs;
  }
}
