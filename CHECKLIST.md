# NexDesk: manual checklist (ZNDX Software)

Start from this folder: `.\target\release\nexdesk.exe`

Signing in can take over a session that is already open on that server.

## Signing in

1. [ ] Connect. The Windows sign-in dialog opens. Press Cancel: the tab closes.
2. [ ] Connect and sign in without "remember me". The desktop appears; typing and mouse work.
3. [ ] Disconnect and connect with "remember me", then once more. The last time you are not asked.
4. [ ] Edit the connection: "Password saved" is shown. "Replace" asks again, "Forget password" removes it.
5. [ ] Connect to a server with an unknown certificate. Windows warns first, and the toolbar then says "Certificate not verified". A server with a certificate that Windows trusts gives no warning and says "Certificate verified".

## Sessions

6. [ ] Resize the window and show the sidebar. The picture fits and is sharp.
7. [ ] Open two sessions. Ctrl+Tab, Ctrl+1 and Ctrl+2 switch at once, also while you type in a session.
8. [ ] Ctrl+Shift+Space opens the list above the session. Type, press Enter. Typing goes to the new session.
9. [ ] Ctrl+Alt+Del in the toolbar opens the security screen on the server.
10. [ ] Full screen, and back with the bar and with Ctrl+Alt+Break.
11. [ ] Unplug the network for 10 seconds. The tab says "Reconnecting" and then continues.
12. [ ] Close NexDesk while connected. It exits within 3 seconds.
13. [ ] Connect to a server that shows a notice before signing in. The notice appears in the tab and can be answered.
14. [ ] In full screen, Alt+Tab and the Windows key act on the server. Outside full screen they act on this computer.
15. [ ] Copy text both ways. Turn off "Share the clipboard", connect again: it no longer works.
16. [ ] Turn on "Share this computer's drives" and connect. The drives are listed in File Explorer on the server.
17. [ ] In full screen, only NexDesk's own bar is at the top, and nothing from the window behind shows.
18. [ ] With an older version installed, NexDesk asks to update. Choose Update: it closes, installs and opens as the new version.

## SSH

19. [ ] Connect to a real Linux server. NexDesk shows a fingerprint, the same as `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` on the server.
20. [ ] Run `htop`, `vim` and `less`. Colours, frames, arrow keys and resizing work, and the wheel scrolls in `less`.
21. [ ] Type å, @, ~ and Ctrl+C. Drag over text and press Ctrl+C: it is copied. Ctrl+V pastes.
22. [ ] Sign in with a key file that has a password. Windows asks for it, and "remember me" stops it from asking again.
23. [ ] Connect to a server that asks for a one-time code after the password. Windows shows the question.
24. [ ] Move the window to a monitor with another scale. The text changes size and stays sharp.

## Serial, Telnet, Rlogin and Raw

25. [ ] Connect a console cable to a switch or router and choose its port. Press Enter: the prompt appears, and commands work.
26. [ ] Pull out the cable while connected. The tab says that the connection was lost, and NexDesk does not hang.
27. [ ] Open the same port in another program first. NexDesk says that another program is using it.
28. [ ] Connect to real equipment with Telnet. The password is not shown while you type it, and `exit` closes the tab.
29. [ ] Connect to a real server with Rlogin. It asks for a password or lets you in, and resizing the window works in `vim`.

## Shortcuts in terminals

30. [ ] In a terminal, try Ctrl+Shift+C and V, Ctrl+Plus, Ctrl+Minus and Ctrl+0, Ctrl+Shift+T and W, and F11.
31. [ ] In a remote desktop, F11 and Ctrl+Shift+W go to the server and not to NexDesk.

## Import, gateways, shared logins, logs and groups

32. [ ] In mRemoteNG, save your connections, and import `confCons.xml` in Settings. Folders are groups, and the count is right. Import it again: nothing is added.
33. [ ] Export, and open the file in Excel. It has no passwords, and æ, ø and å are right.
34. [ ] Choose "Export as .rdp" in a connection, and open the file with Windows' own client. It connects to the same server.
35. [ ] Connect through a real RD Gateway, first with the right password and then with a wrong one. The message says that the gateway did not accept the login.
36. [ ] Connect through a real SSH jump host, with a password and with a key file. NexDesk shows a fingerprint for each server the first time.
37. [ ] Add a shared login, and use it for two servers. Change the password in Settings: both connect with the new one.
38. [ ] Give a group a login and turn its clipboard off. A server in the group signs in with that login, and copying does not work.
39. [ ] Turn on logs and run a few commands over SSH. The file is readable and has no colour codes.
40. [ ] With another window behind NexDesk, it shows faintly and blurred through the home page, Settings and terminals, but not through a remote desktop, also after switching back and forth and in full screen. Turn off "Transparency effects" in Windows: nothing shows through.

## Maintenance and files

Start with a server that nobody needs, and one where someone can press the power button.

41. [ ] Press the power button on the line of an Ubuntu server and choose "Check for updates". The number matches `apt list --upgradable`, apart from updates that Ubuntu holds back.
42. [ ] Do the same with a Proxmox server. The number matches the Updates page in Proxmox. Without a subscription and with the enterprise source on, NexDesk says so.
43. [ ] Check a Windows server in the domain by name. The number matches Windows Update on the server, without the optional updates.
44. [ ] Check a Windows server by IP address or outside the domain. NexDesk explains what is missing, or it works over HTTPS.
45. [ ] Install updates on Ubuntu, and then on Proxmox. The percentage moves, the server does not restart by itself, and NexDesk tells if it needs to.
46. [ ] Pull out the network cable while Ubuntu installs updates. Connect again after some minutes: `sudo dpkg --audit` shows nothing.
47. [ ] Choose "Install updates" for a Windows server. The remote desktop opens, and the updates can be started there.
48. [ ] Restart an Ubuntu, a Proxmox and a Windows server. The question names the right server, and for Proxmox it mentions the virtual machines.
49. [ ] Open the maintenance page while a physical server is on. Its MAC address appears in the connection. Shut it down, and wake it.
50. [ ] Use a shared login with a wrong password on three servers at once. Only one of them gets it, and the others are not tried.
51. [ ] In an SSH session, choose Files. Send a large file and save it back: `sha256sum` is the same. Stop one halfway: nothing is left on the server.

## Scan network

52. [ ] Choose "Scan network" in the sidebar and press Scan. Your router, this computer and your servers are listed with their MAC addresses and vendors, also without internet, and the servers have the right services. Click "IP address" and "Name" to sort, and again to reverse.
53. [ ] Choose SSH on a server. The editor has its address, name and MAC address. Save, and scan again: the line says what it is saved as.
54. [ ] Press the star on a server that is not saved. It is saved, and is under Favourites with the right type. Press it again: it is still saved, but not a favourite.
55. [ ] Start a scan and press Stop, and start one and close the dialog. NexDesk does not hang, and nothing more is added.
