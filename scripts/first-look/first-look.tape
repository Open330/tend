# docs/first-look.gif, the README's first picture. Run record.sh, not this.
Output first-look.gif
Set Shell bash
Set FontFamily "JetBrainsMono Nerd Font Mono"
Set FontSize 18
Set Width 1160
Set Height 600
Set Padding 16
Set Theme "GitHub Dark"
Set TypingSpeed 60ms
# A busy computer drops frames at vhs's 50, and the clip then plays too fast.
Set Framerate 10
Hide
Type "docker exec -it $FIRST_LOOK_BOX tmux attach -t work:shell" Enter
Sleep 1500ms
Show
Sleep 700ms
Type "tend status"
Enter
Sleep 2500ms
Type "tend go"
Sleep 200ms
Enter
Sleep 2600ms
Enter
Sleep 2500ms
