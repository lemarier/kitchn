# Embedded and hardware

Physical consequences are part of the contract.

- Before changing behavior, establish the board revision, firmware, MCU, power
  domain, actuator, which component owns control, and the hazard. Read the
  current schematics, datasheets, errata and local safety rules. Never infer a
  pinout, limit, polarity or safe output state.
- Define safe behavior for boot, reset, brownout, watchdog, lost communication,
  invalid or stale input, and recovery. Safe is not always "off"; derive it from
  the equipment. Account for hardware defaults before firmware runs.
- Keep control ownership deterministic. Remote or model advice is bounded,
  versioned and expiring, maps invalid or missing input to unknown, and never
  bypasses limits, lockouts or interlocks.
- Make transitions, guards, timeouts and retry limits explicit. Check units,
  numeric bounds, timer wrap, memory and queue capacity, interrupt latency and
  DMA ownership against the real target. Distinguish a command accepted from the
  actuator state observed.
- Evidence: link each hazard to an invariant, the code, a test and its result.
  Keep host, simulated, bench and live evidence apart, and say which you have.
  Compiling or passing tests does not make a change safe.
- Keep builds and checks separate from flashing, erasing, calibration and
  actuation. Never run those without explicit authorization for that operation,
  the exact target, the expected effect and a recovery path. If any is unknown,
  continue offline and report what is missing.
