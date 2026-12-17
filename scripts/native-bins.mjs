// Resolve cargo-run invocations of the native fixture seed and nexus42 CLI to
// prebuilt binaries when CI provides them. Without the *_BIN variables the
// original cargo-run command is returned unchanged for local development.
function cargoRunBinary(args) {
  const separator = args.indexOf('--');
  if (separator < 0) return null;
  const cargoArgs = args.slice(0, separator);
  const programArgs = args.slice(separator + 1);
  const packageIndex = cargoArgs.indexOf('-p');
  const binIndex = cargoArgs.indexOf('--bin');
  if (packageIndex < 0 || binIndex < 0) return null;
  const pkg = cargoArgs[packageIndex + 1];
  const bin = cargoArgs[binIndex + 1];
  if (pkg === 'nexus-core-node' && bin === 'native-wire-fixture-seed') {
    return { command: process.env.NEXUS_NATIVE_SEED_BIN, args: programArgs };
  }
  if (pkg === 'nexus42' && bin === 'nexus42') {
    return { command: process.env.NEXUS42_BIN, args: programArgs };
  }
  return null;
}

export function resolveNativeCommand(command, args = []) {
  if (command !== 'cargo' || args[0] !== 'run') return { command, args };
  const prebuilt = cargoRunBinary(args);
  if (!prebuilt?.command) return { command, args };
  return prebuilt;
}
