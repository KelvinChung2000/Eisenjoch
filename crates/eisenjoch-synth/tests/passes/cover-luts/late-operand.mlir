// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

// CHECK-LABEL: hw.module @product_is_late(
// CHECK:      [[PRODUCT:%.+]] = comb.mul %a, %b : i16
// CHECK:      [[LATE:%.+]] = comb.extract [[PRODUCT]] from 15 : (i16) -> i1
// CHECK:      [[LAST:%.+]] = comb.truth_table [[LATE]],
// CHECK:      hw.output [[LAST]] : i1
hw.module @product_is_late(in %a : i16, in %b : i16, in %c : i9, out y : i1) {
  %product = comb.mul %a, %b : i16
  %late = comb.extract %product from 15 : (i16) -> i1
  %c0 = comb.extract %c from 0 : (i9) -> i1
  %c1 = comb.extract %c from 1 : (i9) -> i1
  %c2 = comb.extract %c from 2 : (i9) -> i1
  %c3 = comb.extract %c from 3 : (i9) -> i1
  %c4 = comb.extract %c from 4 : (i9) -> i1
  %c5 = comb.extract %c from 5 : (i9) -> i1
  %c6 = comb.extract %c from 6 : (i9) -> i1
  %c7 = comb.extract %c from 7 : (i9) -> i1
  %c8 = comb.extract %c from 8 : (i9) -> i1
  %0 = comb.and %late, %c0 : i1
  %1 = comb.and %0, %c1 : i1
  %2 = comb.and %1, %c2 : i1
  %3 = comb.and %2, %c3 : i1
  %4 = comb.and %3, %c4 : i1
  %5 = comb.and %4, %c5 : i1
  %6 = comb.and %5, %c6 : i1
  %7 = comb.and %6, %c7 : i1
  %8 = comb.and %7, %c8 : i1
  hw.output %8 : i1
}
