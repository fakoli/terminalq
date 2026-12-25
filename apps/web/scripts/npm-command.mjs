const INSTALL_ARGUMENTS = ["ci", "--no-audit", "--no-fund", "--prefer-offline"];

export function npmInstallInvocation(platform) {
  return {
    command: platform === "win32" ? "npm.cmd" : "npm",
    args: [...INSTALL_ARGUMENTS],
    shell: platform === "win32",
  };
}
