# GObject callback tests

Programs that check GObject's callback dispatch on Kandelo: signals, class
handlers, property bindings, source closures and child watches. They link the
installed `glib` and `libffi` packages, so they test what programs use.

GLib calls callbacks through types with more arguments than the callback
takes. The libraries are compiled with
[`--kandelo-callback-casts`](../../../docs/sdk-workarounds.md#callback-casts)
to allow that, and these tests are the evidence that it covers GObject.

| Program | Checks |
|---|---|
| `gobject-contract` | Seven result types through raw `ffi_call`, generic, swapped and class-handler marshalling, both `GValue` and `va_list`; class-only, connected and swapped emission; source closures |
| `gobject-class-handler-contract` | `g_signal_new_class_handler`, chained overrides, closure cleanup |
| `gobject-binding-lifecycle` | Property bindings torn down by unbinding, by the source and by the target |
| `gobject-child-watch-contract` | One notification per child, its status, and reaping |
| `gobject-type`, `-signals`, `-closure`, ... | Ten of GObject's own test programs, unmodified |

Run them in the dev shell:

```sh
scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/gobject-callback-contract.test.ts'
```

The fixtures are wasm32 only. They run on Node and draw nothing, so they say
nothing about a browser or a display.
