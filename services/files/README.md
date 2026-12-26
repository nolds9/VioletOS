# File bridge

Component 29, AArch64 only: open apps' `/data` and its write-back to Storage, in an address space of their own. The Open Runtime forwards every file call under `/data` here ([runtime/open/vfs.rs](../../runtime/open/vfs.rs), [datalink.rs](../../runtime/open/datalink.rs)); it holds no Storage capability: it maps neither Storage's window nor `/data`'s files, and while the bridge runs Runtime refuses it Storage's lane (`APPSTORE`) and Storage's private files and checkpoints (`FILE_*`, `SAVE`, which it never used). What it still asks of Storage goes through the bridge's `RELAY` and `SECTORS`, below; full-system updates are the bridge's own work (`UPDATE`).

## What it holds

The supervisor ([supervisor.c](../../system/supervisor/supervisor.c) `FILES`) gives this process:

- Storage's 64 KiB window (at 0x0d300000 in Storage, 0x09310000 here), which the Open Runtime mapped at 0x09130000 before: `/data`'s requests to Storage's filesystem server and the installed apps' sectors go through it;
- a Runtime endpoint under its own badge (`FILES_RUNTIME_BADGE`, protocol.rs `FILES_BRIDGE`), on which Runtime serves Storage's lane (`APPSTORE`) and the polls of that job's tickets, and refuses everything else, streams included (`admits`, `dispatch`); while the bridge runs (its inventory bit), Runtime refuses that lane and Storage's private files to the Open Runtime ([runtime/process.rs](../../runtime/process.rs));
- the receive side of one endpoint, which only the Open Runtime holds (its slot 27, badge 9), and a 64 KiB window both map (0x09300000 here, 0x091b0000 in the Open Runtime);
- its own thread (slot 12), allowed up to the Open Runtime's priority (150): it serves at 150, since the Open Runtime waits for each answer, and steps down to 99 while it waits for Storage's lane, so Storage and the lane (100) run (process.rs `sys::pause`);
- its heap, 12 MiB of the app pool, which the process manager maps when the Open Runtime first asks it (pages.rs `FILES_HEAP_PAGES`; the Open Runtime's heap went from 48 to 36 MiB on AArch64, so apps have what they had).

Nothing else: no device, no other endpoint.

It runs the same [data.rs](../../runtime/open/data.rs) the 32-bit Open Runtime runs in itself (built with `--cfg files_bridge`), with [writeback.rs](../storage/writeback.rs) deciding what is sent when, over the same in-memory file system ([fs.rs](../../runtime/open/fs.rs), [fileops.rs](../../runtime/open/fileops.rs)) holding `/data` alone. The background write-back keeps its behaviour: one request a pass, handed to Runtime's Storage lane without waiting ([writeback.rs](../storage/writeback.rs) `Port::send`); the pass is the Open Runtime's loop asking `PASS`. An app's `fsync`, `fdatasync` and `sync` wait as before (`Wait::Sync`): `FSYNC` answers now or gives an id, and the Open Runtime asks `ANSWER` each pass. An `fsync` of a descriptor outside `/data` (`/tmp`, `/apps`, a folder) answers 0 in the Open Runtime without asking the bridge, as on AArch32: nothing there is stored.

## Whose files are where

The bridge keeps only the system's own names in its memory: the dot names (`.settings`, `.grants`, the passcode's record), `networks` and `relay`, and the pieces of a full-system update (`*.ota-staging`, never stored). They are few, small and read at every start, and the write-back ([writeback.rs](../storage/writeback.rs) `load_system`, `pass`) sends them to Storage whole, as before. What apps store cannot make that load fail or grow.

Everything else under `/data` is an app's, and stays on the volume. The bridge applies the path rule and passes the request to Storage for the app ([server.rs](server.rs) `stored`, writeback.rs `direct`), naming the app (`who`), so Storage's own check of the app's names and the app's quota stand behind the bridge's. No byte of an app's file is kept here: a file is as large as its owner's quota allows, and a listing of `/data` joins the names held here with Storage's.

- **Open files.** `OPEN` has Storage open the file and answers its handle ([vfsproto.rs](../storage/vfsproto.rs) `HOPEN`), which the Open Runtime keeps with the descriptor. Reads, writes, sizes and truncation go by the handle (`HREAD`, `HWRITE`, `HSTAT`, `HRESIZE`), so an open file is the file and not whatever its path names now: unlink it or rename another over it and it stays whole in Storage until its last `HCLOSE`. The handles are Storage's, so a fault here loses none of them.
- **Reads and writes that nobody waits in.** `HSEND` hands one piece of a read or write to Runtime's Storage lane and returns; `HTAKE` has the answer. The Open Runtime's thread for that app waits (`Wait::File`) while its loop serves every other call. The write-back takes its turn between two pieces.
- **Rename** is one request and one transaction in Storage: after a power cut the new name has the old file or the new one.
- **Whole-file saves** (`REPLACE`) of an app's file go to Storage as its staged `PUT`, which shows the file under its name when the last piece is there.
- **fsync** commits what Storage holds. Storage counts its commits; the bridge only remembers whether anything was sent since the last one, and a bridge that started again after a fault assumes something was. So fsync cannot answer 0 for a write that no commit covers.
- **Commit in the background**: a change that no fsync follows is committed by a pass of the write-back within about 64 passes, as the system's own files are.

With no data volume (an emulator without a disk) or one that could not be read, nothing is passed on: all of `/data` is in memory here and nothing is kept, as before.

## Each app's view

Every request about a path names who it is for: the app's owner and the origin and text of the manifest it runs under (policy.rs `Profile`, what the Sentinel is asked about), or nobody for the Open Runtime's own requests. Before it touches `/data` the bridge applies the policy's path rule to every path of an app's request, [system/sentinel/decide.rs](../../system/sentinel/decide.rs) `path_rule`, the function the Sentinel decides with: an app reaches `/data/NAME` (a file, or a folder and everything in it) and `/data/NAME.*` and the names its image manifest shares (Settings: `networks`, `relay`, `certificates`); another app's names and the runtime's dot files answer `ENOENT`, `/data` itself is read-only, and a listing of `/data` shows only what the app may reach. Only resolved paths under `/data` are served (no empty, `.` or `..` parts), even for the runtime. The Open Runtime checks the same rule first (through the Sentinel), so for a working runtime this is the second check; it holds even for a call that skipped the first.

The owner a request names is the Open Runtime's word: it guards against the runtime's mistakes (a call path that forgot its check, a descriptor reused under another app), not against a compromised runtime, which can name any app, as it can for the network bridge's slots.

## Faults

A fault in the bridge (a panic is `udf`) restarts it alone: the supervisor starts its thread again at its entry on a fresh stack (`files_warm_restart`, under the Open Runtime's limits in [open_recover.h](../../system/supervisor/open_recover.h): three in a row, eight per boot). The bridge answers the request it was serving with `EIO` (the Open Runtime is waiting in that call), hears the write-back's request with Storage if one is on its way, and starts its heap, the write-back and the sync allowance afresh, `/data` unloaded. Every answer carries how many times it has started; the Open Runtime sees the new number and reads `/data` into it again (`LOAD`) before it asks anything else, and logs `files: the file bridge faulted and was started again (N since boot): that request failed (EIO); /data read again: F saved files, status S`. What fsync said was stored is there; a write not yet written back when it faulted is lost; a sync that was waiting is answered `EIO`. Open descriptors name their path, so they go on. Past the limits a bridge fault is handled as any component's: the system is wired again.

## Requests

[proto.rs](proto.rs) lists them; [server.rs](server.rs) answers. One `Message` each; names and bytes through the window.

| Request | Does |
| --- | --- |
| `STATE`, `LOAD`, `PASS`, `SYNC` | The write-back's state (in every answer's `key`: kept, busy, waiting, wanted, loaded); read `/data` from Storage; one background pass; the runtime's own sync of everything. |
| `FSYNC`, `ANSWER` | An app's `fsync`, `fdatasync` or `sync`: its answer now, or an id to ask about each pass. |
| `STAT`, `READ`, `CREATE`, `WRITE`, `REPLACE`, `RESIZE`, `MKDIR`, `UNLINK`, `RENAME`, `LIST` | The system calls' work on a file or folder under `/data` (fileops.rs), for the app named. At most 56 KiB of data a request; the Open Runtime sends larger reads and writes in pieces. |
| `OPEN`, `HREAD`, `HWRITE`, `HRESIZE`, `HSTAT`, `HCLOSE` | An app's open file by Storage's handle. `OPEN` answers "held here" for a system name, which the requests by path serve. |
| `STATFS` | What the app may still store (`statfs` and `fstatfs` of anything under `/data`): Storage's count of its quota and of the volume above the system's reserve. Zeros with no data volume. |
| `HSEND`, `HTAKE` | One piece of a read or write by handle that neither the bridge nor the Open Runtime waits for; one at a time. |
| `STORED` | Whether Storage holds exactly these bytes for one of the runtime's own small files (the Shield's saved mode). |
| `RELAY` | One of the Open Runtime's remaining requests to Storage's filesystem server, copied through: `UNLOCK` (the volume key at boot), `DISK_INFO`, `APPS_SEAL` and `APPS_CHECK` (the app store's tag), with no path and no app named. Anything else is `EINVAL`. |
| `SECTORS` | Runtime's `APPSTORE` sector requests for the installed apps' extent (appstore.rs `Medium`), the sectors through both windows; never with vfsproto's `VFS` bit nor the boot slot's `SLOT` or `HASH` bits. |
| `SECTORS_SEND`, `SECTORS_TAKE` | A read of the extent (at most 128 sectors) that neither the bridge nor the Open Runtime waits for: `SEND` hands it to Runtime and returns, `TAKE` answers "still reading", or the sectors in the window, or "failed". One at a time; any other use of Storage's window here waits for it first and keeps its bytes for `TAKE` (data.rs `settle`). The Open Runtime's page-ins of sealed bundle files and its check of a large bundle read this way, so its serve loop goes on while Storage reads and decrypts ([runtime/open/pagein.rs](../../runtime/open/pagein.rs)). |
| `UPDATE` | A full-system update's step into the inactive boot slot (runtime/open/update.rs), asked by the runtime alone (an app named is `EPERM`): `UPDATE_INFO` (the slot's size, the running slot, trial), `UPDATE_HASH` (Storage reads back and hashes sectors) or `UPDATE_WRITE` of a staging file (`/data/settings.ota-staging` or `/data/agent.ota-staging` only): the bridge reads the piece from its own `/data`, removes it and writes it into the slot itself (`ENOENT`: nothing staged; `EINVAL`: a bad size or number), so the Open Runtime moves no sector of the boot slot. |

## AArch32

The 32-bit Open Runtime keeps `/data` and Storage's window itself (`mod.rs` selects datalink.rs on AArch64 only; vfs.rs's `Files` is fs.rs there), and the 32-bit catalog has no file bridge: its handset window has under 1 KiB free. The supervisor refuses an AArch64 catalog with an Open Runtime and no file bridge, and maps Storage's window to the bridge whenever it runs.

## Not done yet

- The `/apps` image, the writable layer (`/tmp`, copies of image files, the USB push) and the app store's directory (appstore.rs, which reaches the extent through `SECTORS` and its tag through `RELAY`) are still the Open Runtime's, so it still holds the installed programs and reads sectors of the extent: moving them means a request set for the image and the layer (programs are loaded from the runtime's copy today, `contents`), and appstore.rs running here with `install` and `uninstall` as requests; installs then follow. Full-system updates moved (`UPDATE`); `check` and `apply` were always the supervisor's.
- A program under `/data` does not run on AArch64 (`execve` answers `EACCES`, a launch that it is not a file): programs are loaded from the Open Runtime's own files. No shipped app runs one.

- The system's own names are still held in memory and sent whole. They are small; moving them to the same pass-through would let `fs.rs` leave this process.
- A `MAP_SHARED` mapping of a `/data` file is the mapping process's own pages, kept the file's by two rules ([runtime/open/mapsync.rs](../../runtime/open/mapsync.rs)): what is written to the file (`write`, `pwrite`, a truncation, another mapping's write-back) is copied into every mapping of it at once, and `msync`, `munmap`, `execve` and exit write back only the bytes the process itself changed. So no write-back puts an old byte over a newer one. Unlike Linux, what a process writes into a mapping is seen by `read` and by other mappings only after its write-back.
- `readv`, `writev`, `ftruncate` and directory calls still wait for Storage in the Open Runtime's loop; `read`, `write`, `pread` and `pwrite` do not.
- The 32-bit Open Runtime has none of this: it keeps `/data` in memory as before.
- The large-file code of the earlier design (`remote_size`, `load_lazy`, `write_remote`, eviction after commit) is no longer reached from here and can be removed.

## Tests

[tests/integration/scenarios/filebridge.rs](../../tests/integration/scenarios/filebridge.rs) joins the shipped server.rs, data.rs and decide.rs to the Open Runtime's shipped vfs.rs and datalink.rs through an in-memory link, over the shipped Storage on a test disk: an app's calls (made without the runtime's own check) reach only its own view, a shared name only for an image manifest, a raw request only resolved paths under `/data`; files larger than a request, folders, renames within `/data` and across to and from `/tmp`, an fsync waited for over passes, all back after a restart; a fault answered `EIO`, the bridge started again with `/data` read in again, a synced file kept, an unsynced one gone and the waiting sync answered `EIO`; only the four relayed requests and plain sector requests of the app extent pass `RELAY` and `SECTORS`; an update's piece is written by the bridge from an updater's staging file only, a wrong-sized one kept staged (`the_bridge_writes_an_update_itself`); an fsync outside `/data` answers 0; and, from the sources, that the AArch64 Open Runtime reaches neither Runtime's Storage lane nor Storage's window (Runtime's refusals, of everything but that lane to the bridge and of that lane and the private files to the Open Runtime while the bridge runs, are `the_file_bridge_asks_for_storage_only` in runtime/process.rs). `make test-system` boots it: the Open Runtime logs the bridge's start count from its answer to the unlock and Runtime's answers to its own requests for Storage's lane and private files (`files: the file bridge (component 29) answers (start 1); Runtime refuses this process Storage's lane (1) and files (1)`, 1 being `DENIED`); the emulator's image (cfg `files_fault_probe`, never the handset nor a release) makes the bridge panic once at boot, after `/data` is read, and the request gets `EIO`, the bridge is started again and `/data` is read into it; abi64 then writes, reads back and fsyncs its `/data` marker through it, and another app's fsync is answered beside its calls.
