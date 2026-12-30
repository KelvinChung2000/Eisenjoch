// RUN: opt --technology=../../technologies/xc7 --passes=techmap{map=cells},canonicalize %s | FileCheck %s

hw.module.extern @"$adder"<WIDTH: i32, FIRST: i1>(in %A : i2, in %B : i2, in %CARRY : i1, in %CARRY_IN : i1, out Y : i3, out CARRY_OUT : i1) attributes {verilogName = "$adder"}

// CHECK-LABEL: hw.module @carry_chain(
// CHECK-DAG: [[A:%.+]] = comb.concat %c0_i2, %a : i2, i2
// CHECK-DAG: [[B:%.+]] = comb.concat %c0_i2, %b : i2, i2
// CHECK-DAG: [[PROPAGATE:%.+]] = comb.xor [[A]], [[B]] : i4
// CHECK:     hw.instance "sum" @CARRY4(CI: %false: i1, CYINIT: %ci: i1, DI: [[A]]: i4, S: [[PROPAGATE]]: i4) -> (CO: i4, O: i4)
hw.module @carry_chain(in %a : i2, in %b : i2, in %ci : i1, out y : i3) {
  %false = hw.constant false
  %sum, %next = hw.instance "sum" @"$adder"<WIDTH: i32 = 2, FIRST: i1 = true>(A: %a: i2, B: %b: i2, CARRY: %ci: i1, CARRY_IN: %false: i1) -> (Y: i3, CARRY_OUT: i1)
  hw.output %sum : i3
}
