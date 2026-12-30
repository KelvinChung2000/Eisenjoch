// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

hw.module.extern @CARRY4(in %CI : i1, in %CYINIT : i1, in %DI : i4, in %S : i4, out CO : i4, out O : i4)
hw.module.extern @FDRE<INIT: i1>(in %C : i1, in %CE : i1, in %D : i1, in %R : i1, out Q : i1)

// CHECK-LABEL: hw.module @low_bit_settles_before_the_high_bit(
// CHECK-DAG:  [[LOW:%.+]] = comb.extract %chain.O from 0 : (i4) -> i1
// CHECK-DAG:  [[HIGH:%.+]] = comb.extract %chain.O from 3 : (i4) -> i1
// CHECK:      comb.truth_table [[HIGH]], [[LOW]], %q.Q ->
hw.module @low_bit_settles_before_the_high_bit(in %clock : i1, in %a : i4, in %b : i4, in %d : i1, out y : i1) {
  %false = hw.constant false
  %true = hw.constant true
  %q = hw.instance "q" @FDRE<INIT: i1 = 0>(C: %clock: i1, CE: %true: i1, D: %d: i1, R: %false: i1) -> (Q: i1)
  %chain.CO, %chain.O = hw.instance "chain" @CARRY4(CI: %false: i1, CYINIT: %false: i1, DI: %a: i4, S: %b: i4) -> (CO: i4, O: i4)
  %high = comb.extract %chain.O from 3 : (i4) -> i1
  %low = comb.extract %chain.O from 0 : (i4) -> i1
  %0 = comb.and %high, %low, %q : i1
  hw.output %0 : i1
}

hw.module.extern @DSP48E1<ADREG: i32, AREG: i32, BREG: i32, CREG: i32, DREG: i32, MREG: i32, PREG: i32, USE_DPORT: none>(in %CLK : i1, in %A : i30, in %B : i18, out P : i48)

// CHECK-LABEL: hw.module @output_register_settles_before_a_sum(
// CHECK-DAG:  [[SUM:%.+]] = comb.extract %chain.O from 3 : (i4) -> i1
// CHECK-DAG:  [[PRODUCT:%.+]] = comb.extract %block.P from 0 : (i48) -> i1
// CHECK:      comb.truth_table [[SUM]], [[PRODUCT]] ->
hw.module @output_register_settles_before_a_sum(in %clock : i1, in %a : i4, in %b : i4, in %x : i30, in %y : i18, out r : i1) {
  %false = hw.constant false
  %chain.CO, %chain.O = hw.instance "chain" @CARRY4(CI: %false: i1, CYINIT: %false: i1, DI: %a: i4, S: %b: i4) -> (CO: i4, O: i4)
  %block.P = hw.instance "block" @DSP48E1<ADREG: i32 = 0, AREG: i32 = 1, BREG: i32 = 1, CREG: i32 = 0, DREG: i32 = 0, MREG: i32 = 1, PREG: i32 = 1, USE_DPORT: none = "FALSE">(CLK: %clock: i1, A: %x: i30, B: %y: i18) -> (P: i48)
  %sum = comb.extract %chain.O from 3 : (i4) -> i1
  %product = comb.extract %block.P from 0 : (i48) -> i1
  %0 = comb.and %sum, %product : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @product_register_settles_after_a_sum(
// CHECK-DAG:  [[SUM:%.+]] = comb.extract %chain.O from 3 : (i4) -> i1
// CHECK-DAG:  [[PRODUCT:%.+]] = comb.extract %block.P from 0 : (i48) -> i1
// CHECK:      comb.truth_table [[PRODUCT]], [[SUM]] ->
hw.module @product_register_settles_after_a_sum(in %clock : i1, in %a : i4, in %b : i4, in %x : i30, in %y : i18, out r : i1) {
  %false = hw.constant false
  %chain.CO, %chain.O = hw.instance "chain" @CARRY4(CI: %false: i1, CYINIT: %false: i1, DI: %a: i4, S: %b: i4) -> (CO: i4, O: i4)
  %block.P = hw.instance "block" @DSP48E1<ADREG: i32 = 0, AREG: i32 = 1, BREG: i32 = 1, CREG: i32 = 0, DREG: i32 = 0, MREG: i32 = 1, PREG: i32 = 0, USE_DPORT: none = "FALSE">(CLK: %clock: i1, A: %x: i30, B: %y: i18) -> (P: i48)
  %sum = comb.extract %chain.O from 3 : (i4) -> i1
  %product = comb.extract %block.P from 0 : (i48) -> i1
  %0 = comb.and %sum, %product : i1
  hw.output %0 : i1
}
