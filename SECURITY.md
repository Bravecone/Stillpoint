# Security and privacy

## Report a problem

Please do not describe a security problem in a public issue. Use **Security → Report a vulnerability** in this repository; only the maintainer can read it. Leave out private screenshots and recordings. Corrections are made only to the newest version, without a promise that or when there will be one.

## What Stillpoint does with your data

| | |
|---|---|
| Network | Not used. The programs have no function for it and load none of Windows' networking libraries themselves; this is checked in the finished programs. Parts of Windows that they use, such as the graphics system, are outside our control |
| Captures and recordings | Saved in your folder, or in the program's own data folder. Whoever can read that folder, such as a synchronising service, can read them |
| Scrolling capture | Sends turns of the mouse wheel to the window you chose, and asks it for its scroll position, nothing else. Only that window is captured |
| Clipboard | Written when you copy, and after a capture if that is switched on. Read only when you paste into the editor |
| Keyboard | No monitoring. Windows reports only the shortcuts you set |
| Microphone, computer's sound | Opened only while recording, and only if switched on |
| Records | The last 20 starts and ends, and technical figures of the last recording. No file names, window titles, or contents |
| Rights | Normal user rights. Nothing is changed for other users of the computer |
| Installing | Only if you choose it in Settings. It writes to your user account: the program folder, its earlier versions, Start menu entries, the list of installed apps, and, if you want, the entry for starting with Windows |

A portable copy keeps everything in its own folder.

**The mark of a download.** Windows marks files from the internet and asks before it starts them. The installed copy is a new file without that mark, as with every installer, so Windows does not ask again. Compare the checksum before you install.

**What this rests on.** These statements come from how the programs are built and from our own tests on one computer. There has been no outside review. The source is in this repository.

## Hiding private details

**Hide, Solid** replaces the pixels before a picture is saved. In recordings, every picture is painted over before it is encoded; then the finished file is read again, and it is not kept if the check finds that something shows through.

Know the limits:

- **Blur** can sometimes be reversed. Do not use it for private data.
- The original file is not changed. Do not share it by mistake.
- In a recording, hidden content can move. Play the result once before you share it.

## Is this the real file?

The programs are not code-signed, so Windows cannot name a verified publisher. Every release lists SHA-256 checksums; [how to compare them](docs/GUIDE.md#check-the-download). A checksum shows that a download is complete and unchanged since it was published. It does not prove who made it.

The builds are reproducible. Each package names its commit and tools; whoever builds that commit with the same tools gets the same files, byte for byte, and can so compare a download with the public source ([steps](docs/BUILDING.md#reproducible-builds)).
