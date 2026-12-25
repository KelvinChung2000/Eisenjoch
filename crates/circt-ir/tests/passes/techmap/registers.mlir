// RUN: opt --technology=technologies/xc7 --passes=techmap{map=registers} %s | FileCheck %s

hw.module.extern @"$_DFFE_PP0P_"(in %c "C" : i1, in %d "D" : i1, in %e "E" : i1, in %r "R" : i1, out "Q" : i1) attributes {verilogName = "$_DFFE_PP0P_"}

// CHECK-LABEL: hw.module @initial_value(
// CHECK-NEXT: %state.Q = hw.instance "state" @FDCE<INIT: i1 = true>(C: %clk: i1, CE: %e: i1, CLR: %r: i1, D: %d: i1) -> (Q: i1)
// CHECK-NEXT: hw.output %state.Q
hw.module @initial_value(in %clk : i1, in %d : i1, in %e : i1, in %r : i1, out q : i1) {
  %0 = hw.instance "state" @"$_DFFE_PP0P_"(C: %clk: i1, D: %d: i1, E: %e: i1, R: %r: i1) -> (Q: i1)
  %1 = hw.wire %0 {sv.attributes = [#sv.attribute<"init" = "1'b1">]} : i1
  hw.output %1 : i1
}
