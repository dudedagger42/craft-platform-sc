Craft add-ins demo 5 for macOS, Apple silicon (arm64) only.
Private trial build, not for distribution. UNSIGNED and not notarized.

The Craft add-in protocol is a DRAFT (major 0): it will change, and add-ins built against this
build will need rebuilding.

1. Unzip into a normal folder in your home directory (not Downloads' temporary unzip location,
   not iCloud Drive, not a shared folder): the add-in launch check refuses folders other accounts
   could write to.

2. Clear the download quarantine (the app and the add-in are unsigned):
       xattr -dr com.apple.quarantine <the unzipped folder>
   Or open SolidCraft.app once with right-click > Open, then Open again in the dialog (and System
   Settings > Privacy & Security > "Open Anyway" if macOS offers it). The add-in program
   (addins/fieldcraft/bin/fieldcraft-addin) is started by SolidCraft; the xattr command above
   covers it too.

3. Start: double-click "Start SolidCraft demo.command" (if macOS refuses it: right-click > Open,
   or run it from Terminal). It starts SolidCraft 0.60.0 with Craft add-ins, isolated from an
   installed SolidCraft: it sets SOLIDCRAFT_SETTINGS_DIR and SOLIDCRAFT_RECOVERY_DIR to folders
   inside "data" next to it, so your settings and recovery files are not touched. Update checks and
   usage statistics are off.
   By hand: set those two variables and SOLIDCRAFT_ADDINS to the "addins" folder here, then run
   SolidCraft.app/Contents/MacOS/SolidCraft with a design from "designs".

   SolidCraft.app/   the app (ad-hoc signed)
   addins/           each add-in is a folder with an addin.json; put more add-in folders here
                     (SolidCraft looks in SOLIDCRAFT_ADDINS, a path list; without it, in an
                     "addins" folder next to the executable inside the app bundle)
   designs/          bracket, bracket-goals (parameter arm_t), duct-goals (parameter d), bracket-base
   data/             created on first start; delete it to start fresh (the launcher writes data/settings/addins.json again)
   licences          LICENSE-*, NOTICE (SolidCraft) and FieldCraft's licence files and crate list beside this file;
                     SolidCraft.app has its own list under Contents/Resources/Licenses

Developer add-ins: these add-ins are unsigned, so the Start script turns Preferences > Add-ins >
"Developer add-ins" ON (data/settings/addins.json). With it on, an add-in is pinned the first time
it starts. If you replace an add-in's files, use "Forget pin" on its card in Preferences, or
"Trust this build" when it offers it. With the switch off, unsigned add-ins will not start.
When you launch the app by hand, turn the switch on in Preferences > Add-ins yourself.

FieldCraft: open a design, choose the FieldCraft workspace from the workspace menu. The airflow
check uses the GPU (Metal).
