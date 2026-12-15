# golang.org/x/term for Kandelo

`patches/` lets the `golang.org/x/term` release named in `upstream.env`
build its termios implementation for `GOOS=kandelo`. Go package recipes
apply it to the package's vendored copy with
`scripts/kandelo-go-package.sh`. A package that vendors another release
fails the build; port that release here first. See
[Port Go dependencies](../../../docs/go.md#port-go-dependencies).
