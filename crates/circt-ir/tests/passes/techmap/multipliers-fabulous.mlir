// RUN: opt --technology=technologies/fabulous --passes=map-multipliers,techmap{map=multipliers},remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @accumulate(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "product_0" @MULADD<A_reg: i1 = true, B_reg: i1 = false, C_reg: i1 = false, ACC: i1 = true, signExtension: i1 = false, ACCout: i1 = true>({{.+}}clr: %r: i1
hw.module @accumulate(in %clk : !seq.clock, in %a : i8, in %b : i8, in %r : i1, out y : i16) {
  %c0_i8 = hw.constant 0 : i8
  %c0_i16 = hw.constant 0 : i16
  %a1 = seq.firreg %a clock %clk : i8
  %0 = comb.concat %c0_i8, %a1 : i8, i8
  %1 = comb.concat %c0_i8, %b : i8, i8
  %p = comb.mul %0, %1 : i16
  %s = comb.add %q, %p : i16
  %q = seq.firreg %s clock %clk reset sync %r, %c0_i16 : i16
  hw.output %q : i16
}

// CHECK-LABEL: hw.module @add(
// CHECK: hw.instance "product_0" @MULADD<A_reg: i1 = false, B_reg: i1 = false, C_reg: i1 = false, ACC: i1 = false, signExtension: i1 = true, ACCout: i1 = false>
// CHECK-NOT: comb.add
hw.module @add(in %clk : !seq.clock, in %a : i8, in %b : i8, in %c : i16, out y : i16) {
  %0 = comb.extract %a from 7 : (i8) -> i1
  %1 = comb.replicate %0 : (i1) -> i8
  %2 = comb.concat %1, %a : i8, i8
  %3 = comb.extract %b from 7 : (i8) -> i1
  %4 = comb.replicate %3 : (i1) -> i8
  %5 = comb.concat %4, %b : i8, i8
  %p = comb.mul %2, %5 : i16
  %s = comb.add %p, %c : i16
  hw.output %s : i16
}
