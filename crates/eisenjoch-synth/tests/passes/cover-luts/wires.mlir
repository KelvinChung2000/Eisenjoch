// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

// CHECK-LABEL: hw.module @swap(
// CHECK-NOT:  comb.truth_table
// CHECK-DAG:  [[HIGH:%.+]] = comb.extract %a from 4 : (i8) -> i4
// CHECK-DAG:  [[LOW:%.+]] = comb.extract %a from 0 : (i8) -> i4
// CHECK-DAG:  [[SWAPPED:%.+]] = comb.concat [[LOW]], [[HIGH]] : i4, i4
// CHECK-DAG:  [[ZERO:%.+]] = hw.constant 0 : i4
// CHECK:      hw.output [[SWAPPED]], %b, [[ZERO]] : i8, i4, i4
hw.module @swap(in %a : i8, in %b : i4, out x : i8, out y : i4, out z : i4) {
  %c0_i4 = hw.constant 0 : i4
  %low = comb.extract %a from 0 : (i8) -> i4
  %high = comb.extract %a from 4 : (i8) -> i4
  %both = comb.concat %low, %high : i4, i4
  %none = comb.and %b, %c0_i4 : i4
  %same = comb.or %b, %none : i4
  hw.output %both, %same, %none : i8, i4, i4
}

// CHECK-LABEL: hw.module @inverters(
// CHECK-DAG:  [[NOT:%.+]] = comb.truth_table %a -> [true, false]
// CHECK-DAG:  [[NOR:%.+]] = comb.truth_table %b, %a -> [true, false, false, false]
// CHECK:      hw.output [[NOT]], [[NOR]] : i1, i1
hw.module @inverters(in %a : i1, in %b : i1, out x : i1, out y : i1) {
  %true = hw.constant true
  %0 = comb.xor %a, %true : i1
  %1 = comb.xor %b, %true : i1
  %2 = comb.and %0, %1 : i1
  hw.output %0, %2 : i1, i1
}
