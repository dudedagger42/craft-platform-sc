Craft add-ins demo 5, Windows x64 (private trial build, not for distribution)

The Craft add-in protocol is a DRAFT (major 0): it will change, and add-ins built against this
build will need rebuilding. FieldCraft is included only as a reference add-in: judge the protocol
and the toolkit, not FieldCraft's UI or features.

1. UNZIP INTO A FOLDER UNDER YOUR USER FOLDER, for example C:\Users\<you>\craft-demo. Not on
   another drive (a folder on D:\ or another data drive usually inherits write permission for
   "Authenticated Users", and SolidCraft's add-in launch check refuses an add-in folder that other
   accounts can write to: FieldCraft would show "Not available" and not start). Not into OneDrive,
   a compressed (zipped / NTFS-compressed) folder, or a folder shared with other users either: the
   check refuses folders it cannot read the files of reliably.

2. Start: run "Start SolidCraft demo.cmd". It starts a SolidCraft 0.60.0 build with Craft add-ins,
   isolated from an installed SolidCraft: it sets SOLIDCRAFT_SETTINGS_DIR and SOLIDCRAFT_RECOVERY_DIR
   (plus LOCALAPPDATA and APPDATA) to folders inside "data" next to it, so your settings,
   recovery files and installed app are not touched. Usage statistics and update checks are off.
   Starting it by hand instead: set those variables first, and SOLIDCRAFT_ADDINS to the "addins"
   folder, then run solidcraft\solidcraft.exe with a design from "designs", and turn on
   Preferences > Add-ins > "Developer add-ins" yourself.

  solidcraft\   SolidCraft 0.60.0 with the add-in host. It is built with the "profiling" profile
                (optimised, without link-time optimisation, so it builds faster; the program is
                larger and a little slower than a release build)
  addins\       FieldCraft (stress, airflow, streamlines, vectors, goals sweep), a CAM demo, an
                Echo add-in, and two small demos of what Preferences > Add-ins shows for
                add-ins that cannot run
  designs\      bracket, bracket-goals (parameter arm_t), duct-goals (parameter d), bracket-base
  data\         created on first start; delete it to start fresh (the launcher writes
                data\settings\addins.json again, so Developer add-ins stays on)
  licences      LICENSE-*, NOTICE and THIRD-PARTY-LICENSES.txt in solidcraft\; FieldCraft's licence files
                and the list of the crates it is built from, next to this file

What is new against demo 3/4: add-ins talk to SolidCraft over the new Craft channel transport
(a private pipe per add-in with a token handshake; an add-in may list stdio as a second transport
but SolidCraft starts the first one it lists), every launch is checked against a pin and a list of
file hashes, an add-in that stops answering shows "not responding" with Restart, and each add-in
has its own data folder (data\settings\addins-data).

Developer add-ins: these add-ins are unsigned, so the launcher turns Preferences > Add-ins >
"Developer add-ins" ON (data\settings\addins.json). With it on, an add-in is pinned the first
time it starts. If you replace an add-in's files, use "Forget pin" on its card in Preferences,
or "Trust this build" when it offers it. Turn the switch off and unsigned add-ins will not start.

Windows x64 only. The airflow check uses the GPU (any DirectX 12 / Vulkan GPU).
