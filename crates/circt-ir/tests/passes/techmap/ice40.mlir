// RUN: opt --technology=tests/technologies/ice40 --passes=techmap{map=cells},canonicalize %s | FileCheck %s

hw.module.extern @"$flip_flop"<ASYNC: i1, RESET: i1, FALLING: i1>(in %CLK : i1, in %EN : i1, in %RST : i1, in %D : i1, out Q : i1) attributes {verilogName = "$flip_flop"}
hw.module.extern @"$adder"<FIRST: i1>(in %A : i1, in %B : i1, in %CARRY : i1, in %CARRY_IN : i1, out Y : i2, out CARRY_OUT : i1) attributes {verilogName = "$adder"}

// CHECK-LABEL: hw.module @register(
// CHECK: hw.instance "state" @SB_DFFNESS(C: %clk: i1, E: %e: i1, S: %r: i1, D: %d: i1) -> (Q: i1)
hw.module @register(in %clk : i1, in %d : i1, in %e : i1, in %r : i1, out q : i1) {
  %0 = hw.instance "state" @"$flip_flop"<ASYNC: i1 = false, RESET: i1 = true, FALLING: i1 = true>(CLK: %clk: i1, EN: %e: i1, RST: %r: i1, D: %d: i1) -> (Q: i1)
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @carry_chain(
// CHECK: [[LOW:%.+]].CO, {{.*}} = hw.instance "low" @"$__ICE40_CARRY_WRAPPER"<LUT: i16 = 27030, I3_IS_CI: i1 = true>({{.*}}CI: %ci: i1
// CHECK: hw.instance "high" @"$__ICE40_CARRY_WRAPPER"<LUT: i16 = 27030, I3_IS_CI: i1 = true>({{.*}}CI: [[LOW]].CO: i1
hw.module @carry_chain(in %a : i1, in %b : i1, in %ci : i1, out y : i2) {
  %false = hw.constant false
  %low, %next = hw.instance "low" @"$adder"<FIRST: i1 = true>(A: %a: i1, B: %b: i1, CARRY: %ci: i1, CARRY_IN: %false: i1) -> (Y: i2, CARRY_OUT: i1)
  %high, %last = hw.instance "high" @"$adder"<FIRST: i1 = false>(A: %a: i1, B: %b: i1, CARRY: %false: i1, CARRY_IN: %next: i1) -> (Y: i2, CARRY_OUT: i1)
  hw.output %high : i2
}
