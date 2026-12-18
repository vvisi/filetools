import { displayWindowsPath, formatBytes, formatWindowsPathsInText } from "@/lib/formatters";

describe("formatters", () => {
  it("removes extended Windows path prefixes for display", () => {
    expect(displayWindowsPath("\\\\?\\C:\\Data\\file.txt")).toBe("C:\\Data\\file.txt");
    expect(displayWindowsPath("\\\\?\\UNC\\server\\share\\file.txt")).toBe("\\\\server\\share\\file.txt");
  });

  it("removes drive and UNC verbatim prefixes embedded in displayed error text", () => {
    expect(formatWindowsPathsInText("无法从 \\\\?\\C:\\Data\\源 复制到 \\\\?\\UNC\\server\\share\\目标，请检查边界。"))
      .toBe("无法从 C:\\Data\\源 复制到 \\\\server\\share\\目标，请检查边界。");
  });

  it("formats representative large byte counts", () => {
    expect(formatBytes(1024 ** 4)).toBe("1 TB");
  });
});
