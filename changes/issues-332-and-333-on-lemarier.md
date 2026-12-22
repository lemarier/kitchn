- An expediter's brief carries the pull request's live head, checks, reviews,
  mergeability and open review threads, read by kitchn just before the run. A
  read that failed is named in the brief as a gap.
- `kitchn expedite <PR> --since <sha>` starts a second read from that head,
  also when the earlier review was made outside kitchn; `--note "<text>"`
  gives the reviewer the earlier ask, or an order.
- `kitchn tell` to a review, research or inspection run is refused, with what
  to run instead: it used to say the order was sent, and nothing read it.
