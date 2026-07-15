# image-mark-model

## Status
Integrated. Durable image marks live in `paintingGeometry.ts` / `paintingModel.ts` / `imageMarkModel.ts` without embedding raster bytes in painting JSON.

## Type (`ImageMark`)
- `kind: "image"`
- Durable: `assetId`, `x`, `y`, `width`, `height`
- Presentation metadata: `mimeType`, `naturalWidth`, `naturalHeight`
- Raster bytes stay in the painting asset store under `assetId` only (`painting_save_asset` / `painting_read_asset`)

## Integration boundary (`imageMarkModel.ts`)
| API | Behavior |
| --- | --- |
| `createImageMark` | Strict create after asset store; throws `ImageMarkError` with codes |
| `normalizeImageMarkInput({ strict: true })` | Import/IPC path; rejects embedded raster fields |
| `normalizeImageMarkInput({ strict: false })` | Lenient migrate/load; strips embedded bytes |
| `imageMarkAssetError` | Maps storage/read failures to app-level codes |
| `migrateMark` | Uses lenient normalize for `kind: "image"` |

### Error codes
- `IMAGE_MARK_MISSING_ASSET_ID`, `IMAGE_MARK_INVALID_ASSET_ID`
- `IMAGE_MARK_INVALID_DIMENSION`, `IMAGE_MARK_INVALID_NUMBER`
- `IMAGE_MARK_UNSUPPORTED_MIME`, `IMAGE_MARK_EMBEDDED_RASTER`
- `IMAGE_MARK_ASSET_UNREADABLE`, `IMAGE_MARK_ASSET_MALFORMED`, `IMAGE_MARK_ASSET_ERROR`

## Geometry & interaction
| Operation | Behavior |
| --- | --- |
| `isImage` | kind guard |
| `styleOf` | images use `DEFAULT_STYLE` (no stroke style on mark) |
| `markBounds` | box `{x,y,width,height}` |
| `translated` | shifts `x`/`y`; preserves asset fields |
| `handlesFor` | four resize corners (with shape/redact) |
| `resizedShape` | corner drag for image boxes; keeps assetId / natural size |
| `markHit` / `hitTestMarks` | box hit with 4px pad (same as text/redact) |

## Rendering
| Surface | Behavior |
| --- | --- |
| `renderImageMark` | ready SVG image / loading / unavailable placeholder |
| `bakeToPng` | sync + async asset resolve; missing never throws |
| Cave Wall | loads assets via `paintingReadAsset` into resolve cache |

## Tests
- `bun test tests/paintingModel.test.ts tests/markImageRendering.test.ts tests/imageMarkModel.test.ts`

## Evidence paths
- `src/lib/imageMarkModel.ts` — create/validate/error translation
- `src/lib/paintingGeometry.ts` — `ImageMark`, geometry
- `src/lib/paintingModel.ts` — labels, migrate, describe, manifest, re-exports
- `src/components/paintings/markRendering.tsx` — live + bake
- `src/components/paintings/CaveWallView.tsx` — asset load integration
- `tests/imageMarkModel.test.ts`, `tests/markImageRendering.test.ts`, `tests/paintingModel.test.ts`
