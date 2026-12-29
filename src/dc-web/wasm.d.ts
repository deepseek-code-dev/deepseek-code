declare module 'dc-web-wasm' {
  export default function init(): Promise<unknown>;
  export function run(
    request: (allowTools: boolean) => Promise<string | string[]>,
    execute: (name: 'read_file' | 'write_file', index: number) => Promise<void>,
  ): Promise<string>;
}
