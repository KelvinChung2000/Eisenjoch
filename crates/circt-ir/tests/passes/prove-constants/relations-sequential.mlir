// RUN: opt --passes=prove-constants,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @token_between_two_registers(
// CHECK: %[[ZERO:.*]] = hw.constant 0 : i4
// CHECK: %left = seq.firreg
// CHECK: %right = seq.firreg
// CHECK-NOT: seq.firreg
// CHECK: hw.output %left, %[[ZERO]], %[[ZERO]] : i1, i4, i4
hw.module @token_between_two_registers(in %clk : !seq.clock, in %d : i4, out x : i1, out y : i4, out z : i4) {
  %c0_i4 = hw.constant 0 : i4
  %left = seq.firreg %right clock %clk preset 1 : i1
  %right = seq.firreg %left clock %clk : i1
  %both = comb.and %left, %right : i1
  %word = comb.mux %both, %d, %c0_i4 : i4
  %held = seq.firreg %word clock %clk : i4
  hw.output %left, %word, %held : i1, i4, i4
}

// CHECK-LABEL: hw.module @token_between_two_clocks(
// CHECK: %held = seq.firreg
hw.module @token_between_two_clocks(in %clk : !seq.clock, in %other : !seq.clock, out y : i1) {
  %left = seq.firreg %right clock %clk preset 1 : i1
  %right = seq.firreg %left clock %other : i1
  %both = comb.and %left, %right : i1
  %held = seq.firreg %both clock %clk : i1
  hw.output %held : i1
}

hw.module.extern @eisenjoch_latch1(in %en : i1, in %d : i1, out q : i1)

// CHECK-LABEL: hw.module @latches_that_open_in_one_clock_cycle(
// CHECK: %caught = seq.firreg
hw.module @latches_that_open_in_one_clock_cycle(in %clk : !seq.clock, in %e : i1, out y : i1) {
  %true = hw.constant true
  %first = comb.xor %phase, %true : i1
  %phase = seq.firreg %first clock %clk : i1
  %0 = comb.xor %e, %true : i1
  %open_high = comb.or %first, %e : i1
  %open_low = comb.or %first, %0 : i1
  %high.q = hw.instance "high" @eisenjoch_latch1(en: %open_high: i1, d: %phase: i1) -> (q: i1)
  %low.q = hw.instance "low" @eisenjoch_latch1(en: %open_low: i1, d: %phase: i1) -> (q: i1)
  %both = comb.and %high.q, %low.q : i1
  %caught = seq.firreg %both clock %clk : i1
  hw.output %caught : i1
}

// CHECK-LABEL: hw.module @asynchronous_reset_in_one_clock_cycle(
// CHECK: %caught = seq.firreg
hw.module @asynchronous_reset_in_one_clock_cycle(in %clk : !seq.clock, in %e : i1, out y : i1) {
  %true = hw.constant true
  %false = hw.constant false
  %0 = comb.xor %phase, %true : i1
  %phase = seq.firreg %0 clock %clk : i1
  %set = comb.and %phase, %e : i1
  %flag = seq.firreg %false clock %clk reset async %set, %true : i1
  %both = comb.and %flag, %phase : i1
  %caught = seq.firreg %both clock %clk : i1
  hw.output %caught : i1
}
