// RUN: opt --technology=../../technologies/xc7 --passes=map-truth-tables,techmap{map=cells} %s | FileCheck %s

// The function is a and not b, so entry 2 is high, and `b` is the low index bit.
// CHECK-LABEL: hw.module @asymmetric(in %a : i1, in %b : i1, out y : i1) {
// CHECK: [[WORD:%.+]] = comb.concat %a, %b : i1, i1
// CHECK: [[LOW:%.+]] = comb.extract [[WORD]] from 0 : (i2) -> i1
// CHECK: [[HIGH:%.+]] = comb.extract [[WORD]] from 1 : (i2) -> i1
// CHECK: hw.instance "lut_0" @LUT2<INIT: i4 = 4>(I0: [[LOW]]: i1, I1: [[HIGH]]: i1) -> (O: i1)
hw.module @asymmetric(in %a : i1, in %b : i1, out y : i1) {
  %0 = comb.truth_table %a, %b -> [false, false, true, false]
  hw.output %0 : i1
}
