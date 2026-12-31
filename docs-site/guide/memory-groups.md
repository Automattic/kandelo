# Run programs in a shared memory group

A memory group is a set of processes that run in one shared memory. Programs
that pass buffers to each other, such as a Wayland compositor and its
clients, share them there without copying. Use `kandelo-memgroup` in the
Kandelo terminal to create a group and start programs in it.

Members of a group can read and write each other's memory. Put programs in
the same group only if they may trust one another.

## Start a program in a new group

```sh
kandelo-memgroup --new -- sway
```

The group is created for `sway` and ends when its last member exits. The
programs `sway` starts stay in the group.

Give the group a size and a name with `--memory` and `--name`. Sizes are
bytes, or a number with `K`, `M` or `G`. Without `--memory` a group gets
64 MiB.

```sh
kandelo-memgroup --new --name desktop --memory 512M -- sway
```

## Start another program in the same group

```sh
kandelo-memgroup -n desktop -- foot
```

This fails if no group is called `desktop`. To create the group when it does
not exist yet, add `--create` and the attributes a new group should have:

```sh
kandelo-memgroup -n desktop --create --memory 512M -- foot
```

Whichever command runs first creates the group, and the others join it. A
group that already exists keeps the attributes it was created with.

## Programs that fork a lot

Normally `fork` copies all private memory of the parent, so each child takes
as much of the group's budget as its parent. With `--copy-on-write` the two
share each page until one of them writes to it, and only that page is copied:

```sh
kandelo-memgroup --new --memory 512M --copy-on-write -- ./my-server
```

This suits a server whose children change little of what they inherit. The
drawback shows when the group's memory runs out. Normally `fork` then fails,
and the program can deal with that. With `--copy-on-write` the memory can run
out later, when a program writes to a shared page, and that program is ended.
Give the group room to spare.

## Programs that use the GPU

OpenGL programs and KMS dumb buffers work only in the one group that has the
GPU. Create it with `--gpu`:

```sh
kandelo-memgroup --new --name display --memory 512M --gpu -- sway
```

One group at a time can have the GPU. A second `--gpu` group can be created
after the first has ended. A program in any other group, or in none, gets an
error from the graphics driver.

On a Kandelo computer with a display, the desktop's own group has the GPU. It
is called `display`, and it belongs to the user you are logged in as, because
the computer starts the desktop from your terminal with `kandelo-memgroup`.
While the desktop is running you can start a graphical program in it from any
of your terminals:

```sh
kandelo-memgroup -n display -- modeset
```

The dock and `kandelo-page-terminal --display=kms COMMAND` do the same for you.

## See and stop groups

```sh
kandelo-memgroup --list
kandelo-memgroup --kill desktop
```

`--list` prints the machine's total and each group's id, name, state, size,
memory in use and member process IDs. `--kill` stops a group: it takes no new
members and each member is sent `SIGKILL`. The same information is in
`/proc/kandelo/memgroups/`, and `/proc/PID/memgroup` shows the group one
process runs in. `kandelo-memgroup --help` lists every option, and so does
`man kandelo-memgroup` on a computer that has the manual pages.

## Who can join a group

A group belongs to the user who created it. `--mode` sets who else may use
it, with permission bits like a file's: execute to start programs in it,
write to stop it, and read to list its members. The default, `700`, is the
owner only.

```sh
kandelo-memgroup --new --name shared --mode 770 -- sway
```

## What can go wrong

| Message | Meaning |
| --- | --- |
| `this program has no build for memory groups` | The program's package provides no build for memory groups, so it cannot start in one. It runs normally outside a group. |
| `the machine does not have that much group memory free` | The machine's group memory, or its number of groups, is used up. `--list` shows what is reserved. |
| `another group already has the GPU` | A group created with `--gpu` is still running. |
| `no such group` | No live group has that name or id. |

A program in a group that starts a program with no build for memory groups
does not fail: the new program runs as an ordinary process outside the
group.

## Limits

- A running process cannot move into a group or to another group. It joins
  when it is started.
- A group's size, name and GPU setting are fixed when it is created.
- Programs in a group must be 32-bit builds.
- The machine has a total amount of group memory and a largest number of
  groups, set by the page that embeds Kandelo.

The [memory groups reference](https://github.com/Automattic/kandelo/blob/main/docs/shared-memory-groups.md#creating-joining-and-ending-groups)
has the full rules.
