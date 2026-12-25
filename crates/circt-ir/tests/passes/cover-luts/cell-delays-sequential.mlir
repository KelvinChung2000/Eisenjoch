// RUN: opt --technology=technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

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
