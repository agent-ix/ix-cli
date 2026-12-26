# @agent-ix/ix

`ix` is the Agent IX command-line tool. This package installs a native binary.

## Install

```sh
npm install -g @agent-ix/ix@latest
ix --help
```

From the TypeScript version 0.10.3, this command also switches:

```sh
ix update --registry https://registry.npmjs.org/
```

A plain `ix update` in version 0.10.3 looks in another registry. It fails and
keeps version 0.10.3.

The packages are on `https://registry.npmjs.org/`. If npm has another registry
for the `@agent-ix` scope, that registry is used. To override it once, add
`--@agent-ix:registry=https://registry.npmjs.org/` to the command.

## Other platforms

On a platform without a binary, use the last TypeScript version:

```sh
npm install -g @agent-ix/ix@0.10.3
```

The same command returns to the TypeScript version on any platform. [Switch from the npm
`ix`, and back](https://github.com/agent-ix/ix-cli/blob/main/docs/switch-from-npm.md)
covers credentials and settings.
