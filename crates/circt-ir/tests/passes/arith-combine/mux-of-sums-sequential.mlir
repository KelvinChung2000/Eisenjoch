// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @clock_enable_stays(
// CHECK-NEXT: %q = seq.firreg [[NEXT:%.+]] clock %clk
// CHECK-NEXT: [[SUM:%.+]] = comb.add %q, %b : i8
// CHECK-NEXT: [[NEXT]] = comb.mux %s, [[SUM]], %q : i8
hw.module @clock_enable_stays(in %clk : !seq.clock, in %rst : i1, in %s : i1, in %b : i8, out y : i8) {
  %q = seq.firreg %1 clock %clk : i8
  %0 = comb.add %q, %b : i8
  %1 = comb.mux %s, %0, %q : i8
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @clock_enable_below_a_reset_stays(
// CHECK:      [[SUM:%.+]] = comb.add %q, %b : i8
// CHECK-NEXT: [[HOLD:%.+]] = comb.mux %s, [[SUM]], %q : i8
// CHECK-NEXT: comb.mux %rst, %c0_i8, [[HOLD]] : i8
hw.module @clock_enable_below_a_reset_stays(in %clk : !seq.clock, in %rst : i1, in %s : i1, in %b : i8, out y : i8) {
  %c0_i8 = hw.constant 0 : i8
  %q = seq.firreg %2 clock %clk : i8
  %0 = comb.add %q, %b : i8
  %1 = comb.mux %s, %0, %q : i8
  %2 = comb.mux %rst, %c0_i8, %1 : i8
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @next_value_with_another_use(
// CHECK:      [[B:%.+]] = comb.and %b,
// CHECK-NEXT: [[SUM:%.+]] = comb.add %q, [[B]] : i8
// CHECK-NEXT: hw.output [[SUM]]
hw.module @next_value_with_another_use(in %clk : !seq.clock, in %rst : i1, in %s : i1, in %b : i8, out y : i8) {
  %q = seq.firreg %1 clock %clk : i8
  %0 = comb.add %q, %b : i8
  %1 = comb.mux %s, %0, %q : i8
  hw.output %1 : i8
}
