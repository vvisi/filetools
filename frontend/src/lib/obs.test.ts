import { describe, expect, it } from "vitest";

import { storageLocationSchema } from "@/lib/domain";
import { normalizeObsLocation } from "@/lib/obs";

describe("OBS S3 URI normalization", () => {
  it("emits s3:// and upgrades legacy obs:// input", () => {
    expect(normalizeObsLocation("s3://bucket/a file.txt")).toBe("s3://bucket/a file.txt");
    expect(normalizeObsLocation("obs://bucket/legacy file.txt")).toBe("s3://bucket/legacy file.txt");

    expect(storageLocationSchema.parse({
      storage: "obs",
      location: "obs://bucket/legacy file.txt",
      scope: { profile_id: null, endpoint: null, boundary: "obs://bucket/" },
    })).toEqual({
      storage: "obs",
      location: "s3://bucket/legacy file.txt",
      scope: { profile_id: null, endpoint: null, boundary: "s3://bucket/" },
    });
  });

  it("accepts ? and # in object keys and keeps backslash rejected", () => {
    expect(normalizeObsLocation("s3://bucket/dir/示例文档.一#(副本).pdf")).toBe("s3://bucket/dir/示例文档.一#(副本).pdf");
    expect(normalizeObsLocation("s3://bucket/a/b?c.txt")).toBe("s3://bucket/a/b?c.txt");
    expect(normalizeObsLocation("s3://bucket/d#1/")).toBe("s3://bucket/d#1/");

    expect(() => normalizeObsLocation("s3://bucket/a/b\\c.txt")).toThrow(/反斜杠/);
    expect(() => normalizeObsLocation("s3://bucket/a/../b")).toThrow(/点段/);
  });
});
