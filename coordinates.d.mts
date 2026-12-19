export type PatchCoordinate =
  | { type: "added"; oldLine: null; newLine: number }
  | { type: "removed"; oldLine: number; newLine: null }
  | { type: "context"; oldLine: number; newLine: number }
export declare function patchCoordinates(patch: string): Generator<PatchCoordinate>
