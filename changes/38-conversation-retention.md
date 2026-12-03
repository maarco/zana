Ending a conversation now waits until its terminal jobs are stopped and their logs
and its screenshot are deleted, whether it ends through shutdown or session close.
When Voicebot starts, it also deletes job logs and screenshots that a crashed run
left in its folder, matching exact file names only and never following symlinks.
Clear Transcript now asks for confirmation before it deletes anything.
