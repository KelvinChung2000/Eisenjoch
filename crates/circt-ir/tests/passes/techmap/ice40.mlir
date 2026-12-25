// RUN: opt --technology=tests/technologies/ice40 --passes=techmap{map=cells},techmap{map=arithmetic},canonicalize %s | FileCheck %s

hw.module.extern @"$flip_flop"<ASYNC: i1, RESET: i1, FALLING: i1>(in %CLK : i1, in %EN : i1, in %RST : i1, in %D : i1, out Q : i1) attributes {verilogName = "$flip_flop"}
hw.module.extern @alu<"A_WIDTH": i32, "B_WIDTH": i32, "Y_WIDTH": i32>(in %a "A" : i3, in %b "B" : i3, in %ci "CI" : i1, in %bi "BI" : i1, out "X" : i3, out "Y" : i3, out "CO" : i3) attributes {verilogName = "$alu"}

// CHECK-LABEL: hw.module @register(
// CHECK: hw.instance "state" @SB_DFFNESS(C: %clk: i1, E: %e: i1, S: %r: i1, D: %d: i1) -> (Q: i1)
hw.module @register(in %clk : i1, in %d : i1, in %e : i1, in %r : i1, out q : i1) {
  %0 = hw.instance "state" @"$flip_flop"<ASYNC: i1 = false, RESET: i1 = true, FALLING: i1 = true>(CLK: %clk: i1, EN: %e: i1, RST: %r: i1, D: %d: i1) -> (Q: i1)
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @carry_chain(
// CHECK: hw.instance "sum.slice[0].carry" @"$__ICE40_CARRY_WRAPPER"<LUT: i16 = 27030, I3_IS_CI: i1 = true>(
// CHECK: hw.instance "sum.slice[2].carry" @"$__ICE40_CARRY_WRAPPER"<LUT: i16 = 27030, I3_IS_CI: i1 = true>(
hw.module @carry_chain(in %a : i3, in %b : i3, in %ci : i1, out y : i3) {
  %false = hw.constant false
  %x, %sum, %co = hw.instance "sum" @alu<"A_WIDTH": i32 = 3, "B_WIDTH": i32 = 3, "Y_WIDTH": i32 = 3>(A: %a: i3, B: %b: i3, CI: %ci: i1, BI: %false: i1) -> (X: i3, Y: i3, CO: i3)
  hw.output %sum : i3
}
