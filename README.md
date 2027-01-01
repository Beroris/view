<img src="assets/icon.png" width="64" height="64" alt="">

# View

A light, fast file explorer for Windows, with a viewer for almost everything built in. Browse with tabs, search as you type, and see photos, videos, PDFs, documents, code and 3D models without opening another app. Double-click a photo and it's there, sharp, before you've let go of the mouse. Nothing phones home, and the whole thing is one small exe.

## The file explorer

This is what opens when you start View. It's there for the times File Explorer feels heavy: it's quick and it stays out of the way. Opening a photo, video or document from it opens [the viewer](#the-viewer), which is the same small exe.

- **Home.** Your folders and drives as cards, the folders you've pinned, and the files you opened lately.
- **A list or a grid of thumbnails**, with your places, pinned folders, drives and the network down the side. Sort by name, date, type or size, group by date like File Explorer does, and let each folder keep its own view if you like. Folder sizes can be shown, and sorted by.
- **Tabs.** Ctrl+T for a new one, a middle click to open a folder in one, Ctrl+Shift+T to bring back the one you just closed. Each tab keeps its own history, place and search. A folder opened from another app becomes a tab in the window you already have; Settings can give each its own window instead.
- **Just type to search.** It looks through the open folder and everything below it, on every core. The names it reads are remembered, so the next search only has to look at what's changed since. `kind:image` or `kind:video` narrows it down, `*` and `?` match whole names, and if [Everything](https://www.voidtools.com) is running, View asks it instead and the answer is instant.
- **A preview pane** on the right, when you want one (Alt+P). It is the viewer itself, so it shows everything the viewer does: photos, video, PDFs, documents, code and 3D models. Space pops the file up in a preview window, as it does in File Explorer.
- **The usual file work.** Copy, cut, paste, duplicate, rename, delete, new folders and files, zip and extract. Copy to and Move to in the right-click menu send files to a folder you have open or used lately. Paste a screenshot or some text and it becomes a file. Copies run several files at once, which makes short work of thousands of small ones, with the progress along the bottom of the window and on the taskbar button. Close the window whenever you like: copies, zips and the rest finish in the background. Ctrl+Z undoes renames, moves, copies, deletes and new files. Drag files onto a folder or a tab: they move within a drive and copy to another, with Ctrl and Shift to say otherwise. Drag a box around files to select them. When a file can't be deleted, moved or renamed because it's in use, View names the app that has it open.
- **One right-click menu**, as a plain list in the Windows 10 style, with "Open with" and its apps, copy path, compress and extract. "More options…" brings up Windows' own menu, with other apps' entries.
- **Jump to a folder** (Ctrl+K). Type a few letters of a folder you've been to, or a path, and press Enter. Ctrl+Enter opens it in a new tab.
- **Rename many at once.** Select the files and press F2: find and replace, or number them, and see every new name before anything changes. One Ctrl+Z puts them all back.
- **Folders Windows keeps to administrators.** View says so and offers "Open as administrator": Windows asks, and the folder opens in a window of its own. Files you open from there still run with ordinary rights.
- **Settings in a tab** (Ctrl+,), and F1 for every key.
- **Open folders in View** (Settings, General, or a tick box in the installer). Turn it on and folders opened from other apps come to View instead of File Explorer, and "Show in folder" in a browser opens the folder with the file selected. Apps that start File Explorer themselves are caught as well: a small helper sees the window open and swaps it for View, on the same folder with the same file selected. The installer ticks it the first time; untick it to leave folders with File Explorer. Turning it off, or uninstalling, gives them back. Win+E has a switch of its own beside it, off to begin with.
- **Open and Save dialogs in View** (Settings, General, or a tick box in the installer). When another app asks you for a file, a folder or somewhere to save, View's browser comes up in place of Windows' dialog, with a bar along the bottom for the name, the file types and the Open or Save button. The folders you have open in View are listed at the side, one click away. It's the whole browser: type to search, Space to preview, the preview pane, your pinned folders. It's off unless you turn it on, and apps that are already open pick it up the next time they start. A few keep Windows' dialog: apps that run as administrator, 32-bit apps, apps from the Store, apps that use the old-style dialog, and apps that add their own controls to the dialog. If View can't be started, Windows' dialog comes up as it always did.

It has its own button on the taskbar, with a folder for an icon, so folders and open files don't pile into one.

## The viewer

The viewer opens when you open a file, from View or from anywhere else in Windows. The same viewer fills the explorer's preview pane and the Space preview.

- **Opens instantly.** A 12-megapixel photo is on screen about 80 ms after you open it. View decodes a screen-sized copy first, straight from the JPEG's own data, then the full resolution only if you zoom in past it.
- **Flips through folders.** Opened from the file browser, it goes in the order you see there, and closing it selects the last file you looked at. The images either side of the current one are decoded ahead of time, in the direction you're going. Sort by name (with numbers in order, so `IMG 2` comes before `IMG 10`), name letter by letter, date modified, date created or size. It wraps at the ends, and new or deleted files show up when you come back to the window.
- **Zoom that follows the mouse.** The wheel zooms around the cursor and glides between steps; a touchpad pinch follows your fingers. Drag to pan. Middle-click, or click the percentage, switches between fit and 100%. Past 300% you see real pixels instead of a blur, which you can turn off. Hold Z to look at 100% for as long as the key is down. Turn on "Keep zoom between photos" (Options) and the zoom and place stay put as you flip, for comparing shots.
- **Every common format.** JPEG, PNG, GIF, WebP, BMP, TIFF, ICO, and iPhone photos (HEIC) and AVIF with nothing extra to install, plus JPEG XL and camera RAW when Windows has the codec (see below). Animated GIF, WebP and APNG play, with their own timing and loop counts.
- **Right colours.** Photos with a colour profile (Adobe RGB, Display P3 and so on) are converted to sRGB, so they don't look washed out or oversaturated. EXIF orientation is followed, so phone photos stand the right way up.
- **Transparency shown properly.** On a checkerboard, or on the background, white or black, as you prefer.
- **Rotate and flip**, for viewing, and Ctrl+S saves the turn into a JPEG or TIFF without re-encoding it: View only changes the photo's orientation tag, so not one pixel is touched.
- **Copy and share.** Copy the image (as a PNG and a bitmap, so it pastes anywhere), the file itself, or its path. Open the folder with the file selected, open it with another app, or see its Windows properties.
- **Delete to the Recycle Bin**, with a confirmation you can turn off. It moves on to the next picture, and an Undo button (or Ctrl+Z) puts the file straight back.
- **Filmstrip and grid.** A strip of thumbnails above the toolbar shows where you are in the folder; click one to jump to it, or scroll over it to flip through. Press G for every file in the folder as a grid of thumbnails: arrow keys or the mouse to pick, Enter to open, + and − (or Ctrl and the wheel) for bigger or smaller thumbnails.
- **Edit photos.** Press E to crop (free, or to the original shape, square, 4:3, 3:2 or 16:9), turn, straighten, and change brightness, contrast, saturation and warmth. Save writes over a JPEG or PNG, with Undo there if you change your mind; Save a copy writes `Photo (edited).jpg` beside the original instead.
- **Edit text files.** Open a text file, code, Markdown, JSON or CSV in a window of its own and press E, or click the pencil. You can undo and redo, find and replace (Replace all undoes in one step), go to a line, and wrap long lines or let them run on. Ctrl+S saves with the encoding and line endings the file had, and leaves a missing last newline missing. The new text goes into a second file that then takes the old one's place, so a full disk or a power cut doesn't cost you the file you had. In a folder where View can't make a second file, or on a drive that won't swap the two, it writes over the file itself, after it puts your text in the recovery folder described below. If another program has changed or deleted the file, View asks before it saves, and it asks before it closes on changes you haven't saved. In a file that mixes line endings, the lines you leave alone keep theirs, except where a large change to repeated lines leaves View unable to tell which is which. Files over 10 MB, and files with parts that aren't plain text, can't be edited, and View says so when you press E.
- **Unsaved text is kept.** While you edit, View writes a copy of unsaved text to `%APPDATA%\View\recovery` (`View settings\recovery` in the portable version) a few seconds after you type. If View or the PC stops, opening the file again offers to bring the text back. View deletes the copy when you save or choose "Don't save". The copies are plain, unencrypted text. One whose file you never open again stays in that folder until you delete it.
- **Trim and split videos.** Press E on a video, or click the scissors, and drag the two handles to keep just the part you want, or press I and O to start and end where it's playing. Press S (or Split) to cut the video in two where it's playing, as often as you like; click a part to pick it, then press Delete to take it out and the bar closes up over the gap, or remove just that part's sound so the picture plays on silent. Ctrl+Z undoes a step and Ctrl+Y does it again. The bar shows the sound in a lane of its own, so you can see what's silent, and the time reads where you are in the video as it'll be saved, out of how long it'll be. Splits can be dragged to move them. The picture is copied across as it is, never re-encoded, so it's quick and stays as sharp as it was; the catch is that a piece of video can only start on a key frame, so the start, and the split after a deleted part, snap back to the nearest one. Works with H.264 and HEVC videos (most phone and camera ones), and saves over an MP4 or MOV, with Undo, or as a copy. One AAC sound track is kept, as most of these videos have. If yours has other sound, subtitles or chapter names, View says before you start that they'll be left out, and saves only a copy, so the original keeps them. It does the same when it can't tell, as with an MKV.
- **Drag a photo out** into an email, a chat or another folder: hold Ctrl and drag, or just drag when the whole picture fits on screen in full screen. **Set as desktop background** is in the menu.
- **Information panel.** Press I, or click the file's name at the top of any window. Size, format, colour space, bit depth, frames, file dates, and the camera's details: camera, lens, exposure, aperture, ISO, focal length, flash, white balance and location. Drag across any of it, or double-click a word, to select it and copy it with Ctrl+C. The same goes for messages, dialogs and the Space preview's file cards.
- **Videos and music.** Videos and songs sit in the folder with your pictures and play right there, through Windows' own Media Foundation, so whatever Windows can play, View can. Click to play or pause, drag along the bar to seek, and double-click for full screen. Point at the speaker button and a volume slider slides out beside it. Songs show their cover, title, artist and album. Play faster or slower (0.25× to 2×) from the speed button or with > and <. Step a paused video a frame at a time with , and ., and Ctrl+C copies the frame on screen. Go to another file and back and a video carries on where you left it; turn on "Remember video positions after closing" (Options) and it does after you close View too, which suits films.
- **The picture gets the window.** No title bar: the name and window buttons float over the top of the photo, the tools sit in a frosted-glass bar at the bottom, and the arrows only appear when the mouse nears a side. All of it fades when the mouse rests, and Tab hides it altogether. One picture fades into the next. Light, dark or Windows' own theme, in your Windows accent colour.
- **Space to preview, in File Explorer.** Turn it on in the installer or in Settings (General), then select any file in Explorer or on the desktop and press Space. Pictures open in a window sized to them, videos at a size you can watch, and songs play with their cover. PDFs show their pages, Markdown is laid out like a page, code and JSON are coloured, and CSV files show as a table. SVG files show as the picture they draw, sharp at any zoom (Ctrl and the wheel, or + and −); like Markdown and web pages, they have a Visual and Text switch at the top for seeing the code instead. PowerPoint slides show as they look, with their layouts, theme colours and fonts, pictures, tables and shapes; Word and Excel files show their text and tables; archives (zip, 7z, RAR, and tar on its own or packed with gzip, bzip2, xz or Zstandard) show their folders, which open with a click, fonts show their letters at several sizes, and folders show how many files they hold, how big they are, and a few of their pictures. Pages and text glide when you scroll. Select text by dragging, in PDFs too (double-click picks a word, and holding the mouse past the edge carries on down the document), then copy it with Ctrl+C or the Copy button. Hold Alt and drag to move a zoomed-in PDF or drawing about by hand; zoomed out, a PDF sits in the middle of the window, and you can scroll up until its first page does too. Over a page, the name at the top gets out of the way, and comes back when the mouse is near it. Ctrl+F finds text (F3 or Enter for the next match; the box takes clicks, drags, double-clicks, Shift with the arrows, Ctrl+A, cut and paste like any other), and Ctrl+G, or clicking the page number, goes to a page. Scanned PDFs with no text in them are read with Windows' text recognition, so you can find and select their text too. Each document opens where you left it. 3D models (STL, 3MF, OBJ, STEP parts and assemblies from CAD programs, glTF and GLB, FBX, PLY, OFF, 3DS, COLLADA, AMF, VRML and X3D) show in 3D with their size in millimetres: drag to turn them, Shift+drag or the middle button to move them, and scroll to zoom in on the spot under the mouse; double-click sets them straight again. Their toolbar steps through the front, right, top and left views, draws them solid, with their triangles' edges, or as a see-through wireframe, switches between perspective and orthographic, and turns them like a turntable. The ruler measures: click two points on the model (it snaps to corners) for the distance between them in millimetres, with how far apart they are along each axis; Ctrl+C copies it. A model lying on its back stands up with Up axis in the right-click menu (Z, Y or X up), or U: SolidWorks, Inventor and Creo draw Y up, while slicers and most others use Z. For STEP, STL, OBJ and the other kinds of file that don't say which way is up, View remembers your pick for every file of that kind. In a window of their own, the arrows turn them (Shift moves them), 1, 3 and 7 show the front, right and top (Ctrl for the opposite side), 0 or Home goes back, and W, P, U, M and Space are the shading, the projection, the up axis, measuring and the turntable. Other files show their thumbnail, type, size and date. Space or Esc closes it, and the arrow keys move to the next file with the preview following. It closes when you click away, like a pop-up; or, picked in Options, it stays open on top of everything, or stays open like any other window that comes back up with Explorer. Kept open, it can be dragged by its top edge. It's a tiny helper that starts when you sign in (about 2 MB of memory, no CPU while you're not pressing keys), and it's off unless you turn it on.
- **Big and broken files are safe.** A 384-megapixel PNG opens in under half a second at screen size. Files that are cut short show what's there; files that aren't images, or say they're impossibly large, get a plain message instead of a crash.

## Formats

| Format | Opens |
|---|---|
| JPEG, PNG, GIF, BMP, TIFF, ICO, JPEG XR, DDS | Always, using Windows' own codecs |
| WebP, animated WebP, APNG, animated GIF | Always, using View's own decoders |
| HEIC / HEIF (iPhone photos) | Always, using View's own decoder: a 12-megapixel photo in about 90 ms |
| AVIF | Always: Windows' codec when "AV1 Video Extension" is installed, View's own decoder when it isn't |
| JPEG XL | With "JPEG XL Image Extension" from the Microsoft Store |
| Camera RAW (CR2, CR3, NEF, ARW, DNG and others) | With "Raw Image Extension" from the Microsoft Store |
| Video: MP4, MOV, MKV, WebM, AVI, WMV and others | Always for H.264, VP9 and the common ones, using Windows' Media Foundation. HEVC and AV1 need their Microsoft Store extensions |
| Music: MP3, M4A, AAC, FLAC, WAV, Ogg, Opus, WMA | Always, using Windows' Media Foundation |

If a codec is missing, View says which extension to install instead of failing quietly. **About View** in the menu lists what this PC can open.

## Keys

| Key | What it does |
|---|---|
| Right, Left, Space, Backspace, Page Down, Page Up | Next and previous file |
| Space or K (video or song) | Play and pause |
| J / L, Shift+Left / Shift+Right | Back or forward 10 seconds / 5 seconds |
| M | Mute (point at the speaker button for the volume slider, or turn the wheel over it) |
| Home / End | First / last image in the folder |
| Up / Down | Pan when zoomed in, otherwise previous / next |
| Ctrl+Left / Ctrl+Right | Pan sideways |
| Mouse wheel | Zoom around the cursor (or next and previous: right-click → Options) |
| + / − | Zoom in / out |
| Ctrl+0 / Ctrl+1 | Fit to window / actual size |
| Middle-click | Switch between fit and 100% |
| F11, F, Alt+Enter, double-click | Full screen |
| Esc | Leave full screen, then close the information panel (and close View, if you turn that on) |
| R / Shift+R | Rotate right / left |
| H / V | Flip horizontally / vertically |
| I | Information panel |
| Ctrl+C | Copy the image, the video frame on screen, or the selected text |
| Ctrl+Alt+C / Ctrl+Shift+C | Copy the file / its path |
| Delete | Move to the Recycle Bin |
| Ctrl+Z | Put back the last file deleted |
| G | All files in the folder as a grid |
| E | Edit a photo (crop, straighten, light and colour) or a text file, or trim a video |
| Ctrl+S, Ctrl+F, Ctrl+H, Ctrl+G (editing text) | Save, find, replace, go to a line |
| Ctrl+Z, Ctrl+Y (editing text) | Undo and redo, also past a save and after leaving editing, while the file stays open |
| Esc (editing text) | Close the find bar, then leave editing as Done does, asking first about unsaved changes |
| > / < (video) | Faster / slower |
| Ctrl+O | Open a file |
| Ctrl+E | Show in its folder |
| Ctrl+Enter | Windows properties |
| F5 | Reload |
| F1 | About View, and which formats this PC can open |
| Tab | Hide all of View's controls |
| Mouse back / forward buttons | Previous / next image |
| Right-click, Menu key | Everything else: sorting, appearance and options |

In the file browser, F1 lists every key. The ones worth knowing first:

| Key | What it does |
|---|---|
| Enter / Space | Open / preview |
| Backspace, Alt+Left / Alt+Right, Alt+Up | Back, forward, up a folder |
| Any letters | Search this folder and the ones below |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T | New tab / close tab / reopen the closed one |
| Ctrl+K | Jump to a folder |
| Ctrl+N | New window |
| Ctrl+C / Ctrl+X / Ctrl+V, Ctrl+D | Copy / cut / paste (a copied picture or text becomes a file), duplicate |
| F2, Delete, Shift+Delete | Rename (one or several), delete, delete for good |
| Ctrl+Z | Undo |
| Ctrl+Shift+N | New folder |
| Ctrl+Shift+1 / Ctrl+Shift+2 | Details / grid |
| Alt+P | Preview pane |
| Ctrl+H | Hidden files |
| Ctrl+, | Settings |

## Install

Download **View-&lt;version&gt;-Setup.exe** from [Releases](https://github.com/Beroris/view/releases/latest) and run it. It installs for you only, so it doesn't ask for admin rights. It adds View to the Start menu, where it opens the file browser, and to "Open with" for the files it shows. To make View the default, tick the last option in the installer, or go to Settings → Apps → Default apps → View. Uninstall it from Settings → Apps like any other app.

To run View without installing, download **View-&lt;version&gt;-Portable.exe** instead. Run it from anywhere, a USB stick included. It keeps its settings in a "View settings" folder beside itself rather than in your profile.

Both keep themselves up to date. A few seconds after a window opens, at most once a day, View looks at its releases here; a newer one downloads in the background, is checked against the SHA-256 GitHub lists for it, and goes in when you close View. "Install View … now" in the menu does it straight away and opens your file again. "Check for updates" in Options looks right away, and "Update View automatically" there turns it off. The file browser has the same under About in its settings (Ctrl+,).

### Linux and macOS

There's a lean build for Linux and macOS, `bero-view`, on the same engine. It opens JPEG, PNG, GIF, WebP, BMP, TIFF, ICO, HEIC and AVIF, with animation, and has the browsing, zooming, rotating, information panel, delete-to-bin and copy of the Windows app. It decodes and draws everything itself, so it needs no GPU, toolkit or system codecs. It doesn't have the rest yet: video and music, PDFs and documents, editing, text in photos, the grid and filmstrip, colour profile conversion, or JPEG XL and RAW. There are no packages yet, so build it from source (below). It is new and has only been run on Windows so far; for Linux and macOS it is known to compile, and no more than that.

## Resource use

Measured on the release build on Windows 11, with a 2560×1440 monitor and a Radeon RX 6800 XT.

| | |
|---|---|
| Download | 12 MB single exe, no runtime needed |
| Open a 12 MP JPEG, from double-click to picture on screen | 80 ms |
| Open a 48 MP JPEG | 190 ms |
| Next image in a folder of 1600×1000 JPEGs | ready before you press the key; 9 ms each to prefetch |
| Memory with a small image open | 39 MB private |
| Memory after flipping through 150 photos | 136 MB private; only images near the current one are kept |
| CPU while showing an image | 0 ms over 10 s |
| Space preview helper, waiting | 1.8 MB private |

## Report a problem

Choose "Report a problem" in Settings, under About, or in the right-click menu of a picture. It opens a form on GitHub in your browser with View's version and Windows' filled in, and nothing else. You write the rest and press Submit there. You need a GitHub account, and reports are public, so leave out passwords and private details.

## Build

You need Rust 1.93 or newer.

```sh
cargo build --release -p view-windows        # target/release/view.exe
cargo build --release -p view-desktop        # target/release/bero-view, for Linux and macOS
cargo test --workspace
pwsh scripts/package-windows.ps1             # dist/: the installer and the portable exe (needs Inno Setup 6)
```

Other tools:

```sh
cargo run --release -p view-core --example fixtures -- <dir>   # test images: orientation, colour profiles, animation, damaged files…
cargo run --release -p view-core --example pdftext -- <pdfs>   # the text View finds in PDFs, page by page, with timings
cargo run --release -p view-core --example decodebench -- <files>   # timings for View's own decoders
bero-view --render <picture> <out.png>                         # draw one frame to a file with no window, with timings
view.exe --decode-bench <files>                                # decode timings, written to %TEMP%\view-bench.txt
set VIEW_TRACE=1                                               # startup and decode timings in %TEMP%\view-trace.txt
node scripts/gen_icon.mjs                                      # redraw the icons
```

## Layout

| Path | What |
|---|---|
| `crates/view-core` | Platform-neutral: folder scanning and natural sorting, zoom and pan, the decoded-image cache, EXIF orientation and metadata, colour profile names, settings, the GIF, WebP, APNG, HEIC and AVIF decoders, the 3D model readers (STL, 3MF, OBJ, STEP, glTF, FBX, PLY, OFF, 3DS, COLLADA, AMF, VRML and X3D), the PDF text reader (with decryption for PDFs that open without a password), the zip, 7z, RAR and tar listing, the SVG renderer, the Word and Excel readers, PowerPoint slides laid out with their layouts, masters and themes, and the text, Markdown and CSV parsing behind the previews, and the photo edits (crop, straighten, light and colour). No OS calls. |
| `platforms/windows` | The Windows app, viewer and file browser: Win32, Direct2D on Direct3D 11, WIC for decoding and colour management, DirectWrite, Media Foundation for video and music, Windows' PDF renderer, and Direct3D for 3D models. |
| `platforms/desktop` | `bero-view`, for Linux and macOS: winit for the window, every pixel decoded and drawn on the CPU across all cores. `packaging/bero-view.desktop` is the menu entry for Linux. |
| `installer` | The setup wizard (Inno Setup), built by `scripts/package-windows.ps1`. |
| `assets/fonts` | Geist, the interface font, built into the exe (SIL Open Font License; see `Geist-LICENSE.txt`). |

## Privacy

There's no account and no telemetry. The one thing View does online is look for a new version: once a day at most, it asks GitHub what the latest release is, and downloads it from github.com if it's newer. It sends nothing about you or your files. Turn off "Update View automatically" in Options and View never connects to the internet by itself. "Report a problem" opens GitHub in your browser when you choose it: the address has View's version and Windows' in it, and nothing is posted until you press Submit there. Settings are in `%APPDATA%\View\settings.json`. The file names remembered for search stay on your PC, in `%LOCALAPPDATA%\View\search`, and Settings, Search turns that off and deletes them.

## Thanks

To [rustyfiles](https://github.com/gelenmedya/rustyfiles), for the ideas of copying files side by side and of keeping search up to date from the drive's own record of changes. The code here is View's own.

## License

GPL-3.0. See [LICENSE](LICENSE). The Geist font in `assets/fonts` keeps its own SIL Open Font License.
