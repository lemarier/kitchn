- After a reboot, a cook or inspection whose pane came back as a plain shell
  shows as failed instead of working, and holds no seat. `kitchn recover` and
  `kitchn reopen` close that shell and resume the cook.
- The watcher starts with Rex's server, so after a reboot the boards come
  back by themselves. Another program that has its old pid no longer counts
  as the watcher.
