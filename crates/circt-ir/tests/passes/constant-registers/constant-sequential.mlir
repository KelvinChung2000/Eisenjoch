// RUN: opt --passes=constant-registers,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @chain(
// CHECK-NEXT: hw.output %d
hw.module @chain(in %clk : !seq.clock, in %d : i8, out y : i8) {
  %c0_i8 = hw.constant 0 : i8
  %sum = comb.add %b, %d : i8
  %b = seq.firreg %a clock %clk : i8
  %a = seq.firreg %c0_i8 clock %clk : i8
  hw.output %sum : i8
}

// CHECK-LABEL: hw.module @every_value_is_the_same(
// CHECK-NEXT: %c3_i8 = hw.constant 3 : i8
// CHECK-NEXT: hw.output %c3_i8
hw.module @every_value_is_the_same(in %clk : !seq.clock, in %rst : i1, in %en : i1, out y : i8) {
  %c3_i8 = hw.constant 3 : i8
  %a = seq.firreg %0 clock %clk reset async %rst, %c3_i8 preset 3 : i8
  %0 = comb.mux %en, %c3_i8, %a : i8
  hw.output %a : i8
}

// CHECK-LABEL: hw.module @another_preset(
// CHECK: %a = seq.firreg %false clock %clk preset 1 : i1
hw.module @another_preset(in %clk : !seq.clock, out y : i8) {
  %c0_i8 = hw.constant 0 : i8
  %a = seq.firreg %c0_i8 clock %clk preset 1 : i8
  hw.output %a : i8
}

// CHECK-LABEL: hw.module @another_reset_value(
// CHECK: %a = seq.firreg %false clock %clk reset sync %rst, %true : i1
hw.module @another_reset_value(in %clk : !seq.clock, in %rst : i1, out y : i8) {
  %c0_i8 = hw.constant 0 : i8
  %c1_i8 = hw.constant 1 : i8
  %a = seq.firreg %c0_i8 clock %clk reset sync %rst, %c1_i8 : i8
  hw.output %a : i8
}

// CHECK-LABEL: hw.module @two_constants(
// CHECK: seq.firreg
hw.module @two_constants(in %clk : !seq.clock, in %s : i1, out y : i8) {
  %c0_i8 = hw.constant 0 : i8
  %c1_i8 = hw.constant 1 : i8
  %0 = comb.mux %s, %c0_i8, %c1_i8 : i8
  %a = seq.firreg %0 clock %clk : i8
  hw.output %a : i8
}
