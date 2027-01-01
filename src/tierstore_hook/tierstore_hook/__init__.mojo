"""The update hook and the config hook of the Mojo tierstore (step T18 of
docs/design/mojo-tierstore.md): hostkeeper's contract of `tierstore
update-hook` and `tierstore config-hook`, the record of both, the systemd
arm's `prepare` and `rollback` over the ports of the machine, and the command
line of `update-hook install-binary` (step T19), and the ports of a real host
(`Machine` over a root directory and a `Runner` of programs, step T19a) with the
steps and the install form on this machine.
"""
