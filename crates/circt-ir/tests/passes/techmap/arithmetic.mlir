// RUN: opt --technology=technologies/xc7 --passes=techmap{map=arithmetic},canonicalize %s | FileCheck %s

hw.module.extern @alu<"A_SIGNED": i32, "A_WIDTH": i32, "B_SIGNED": i32, "B_WIDTH": i32, "Y_WIDTH": i32>(in %a "A" : i4, in %b "B" : i3, in %ci "CI" : i1, in %bi "BI" : i1, out "X" : i4, out "Y" : i4, out "CO" : i4) attributes {verilogName = "$alu"}

// CHECK-LABEL: hw.module @carry_chain(
// CHECK: hw.instance "sum.genblk1.slice[0].genblk1.carry4" @CARRY4(CI: %false: i1, CYINIT: %ci: i1, DI: %a: i4, S: [[PROPAGATE:%.+]]: i4) -> (CO: i4, O: i4)
hw.module @carry_chain(in %a : i4, in %b : i3, in %ci : i1, out y : i4) {
  %false = hw.constant false
  %x, %sum, %co = hw.instance "sum" @alu<"A_SIGNED": i32 = 0, "A_WIDTH": i32 = 4, "B_SIGNED": i32 = 0, "B_WIDTH": i32 = 3, "Y_WIDTH": i32 = 4>(A: %a: i4, B: %b: i3, CI: %ci: i1, BI: %false: i1) -> (X: i4, Y: i4, CO: i4)
  hw.output %sum : i4
}
