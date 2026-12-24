export interface NpmInstallInvocation {
  readonly command: "npm" | "npm.cmd";
  readonly args: readonly string[];
  readonly shell: boolean;
}

export function npmInstallInvocation(platform: string): NpmInstallInvocation;
