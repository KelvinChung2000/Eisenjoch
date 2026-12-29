// RUN: opt --passes=constant-registers,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @bits_loaded_through_a_mux(
// CHECK: [[LOADED:%.+]] = comb.extract %d from 0 : (i8) -> i3
// CHECK: %a = seq.firreg [[NEXT:%.+]] clock %clk reset sync %rst, %c0_i3 : i3
// CHECK: [[NEXT]] = comb.mux %en, [[LOADED]], %a : i3
// CHECK: [[VALUE:%.+]] = comb.concat %c0_i2, %a, %c0_i3 : i2, i3, i3
// CHECK: hw.output [[VALUE]]
hw.module @bits_loaded_through_a_mux(in %clk : !seq.clock, in %rst : i1, in %en : i1, in %d : i8, out y : i8) {
  %c0_i8 = hw.constant 0 : i8
  %c0_i2 = hw.constant 0 : i2
  %c0_i3 = hw.constant 0 : i3
  %low = comb.extract %d from 0 : (i8) -> i3
  %word = comb.concat %c0_i2, %low, %c0_i3 : i2, i3, i3
  %0 = comb.mux %en, %word, %a : i8
  %a = seq.firreg %0 clock %clk reset sync %rst, %c0_i8 : i8
  hw.output %a : i8
}

// CHECK-LABEL: hw.module @bits_of_the_preset(
// CHECK: %a = seq.firreg %d clock %clk preset 2 : i2
// CHECK-NEXT: [[VALUE:%.+]] = comb.concat %true, %a, %false : i1, i2, i1
// CHECK-NEXT: hw.output [[VALUE]]
hw.module @bits_of_the_preset(in %clk : !seq.clock, in %d : i2, out y : i4) {
  %true = hw.constant true
  %false = hw.constant false
  %word = comb.concat %true, %d, %false : i1, i2, i1
  %a = seq.firreg %word clock %clk preset 12 : i4
  hw.output %a : i4
}

// CHECK-LABEL: hw.module @bits_that_move_within_the_register(
// CHECK: %a = seq.firreg {{%.+}} clock %clk preset 1 : i4
hw.module @bits_that_move_within_the_register(in %clk : !seq.clock, out y : i4) {
  %low = comb.extract %a from 0 : (i4) -> i3
  %top = comb.extract %a from 3 : (i4) -> i1
  %rotated = comb.concat %low, %top : i3, i1
  %a = seq.firreg %rotated clock %clk preset 1 : i4
  hw.output %a : i4
}

// CHECK-LABEL: hw.module @bits_of_a_register_with_an_enable(
// CHECK: [[LOADED:%.+]] = comb.extract %d from 0 : (i8) -> i3
// CHECK: %a = seq.firreg [[NEXT:%.+]] clock %clk : i3
// CHECK: [[NEXT]] = comb.mux %en, [[LOADED]], %a : i3
hw.module @bits_of_a_register_with_an_enable(in %clk : !seq.clock, in %en : i1, in %d : i8, out y : i8) {
  %c7_i8 = hw.constant 7 : i8
  %low = comb.and %d, %c7_i8 : i8
  %a = seq.compreg.ce %low, %clk, %en : i8
  hw.output %a : i8
}
