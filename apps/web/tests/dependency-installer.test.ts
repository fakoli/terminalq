import { describe, expect, it } from "vitest";

import { npmInstallInvocation } from "../scripts/npm-command.mjs";

const installArguments = ["ci", "--no-audit", "--no-fund", "--prefer-offline"];

describe("dependency installer command", () => {
  it("invokes npm directly on POSIX hosts", () => {
    expect(npmInstallInvocation("linux")).toEqual({
      command: "npm",
      args: installArguments,
      shell: false,
    });
  });

  it("uses a Windows shell to invoke the npm.cmd shim", () => {
    expect(npmInstallInvocation("win32")).toEqual({
      command: "npm.cmd",
      args: installArguments,
      shell: true,
    });
  });
});
