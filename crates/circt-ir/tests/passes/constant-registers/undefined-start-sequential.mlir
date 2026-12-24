// RUN: opt --passes=constant-registers %s | FileCheck %s

// CHECK-LABEL: hw.module @may_start_with_zero(
// CHECK: %a = seq.firreg
hw.module @may_start_with_zero(in %clk : !seq.clock, in %en : i1, out y : i8) {
  %c3_i8 = hw.constant 3 : i8
  %a = seq.firreg %0 clock %clk : i8
  %0 = comb.mux %en, %c3_i8, %a : i8
  hw.output %a : i8
}
