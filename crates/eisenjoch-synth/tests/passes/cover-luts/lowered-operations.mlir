// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

// CHECK-LABEL: hw.module @shift_divide_index(
// CHECK-NOT:  {{comb.shl|comb.divu|hw.array|synth.}}
// CHECK:      hw.output
hw.module @shift_divide_index(in %a : i4, in %b : i4, in %i : i2, out x : i4, out y : i4, out z : i2) {
  %0 = comb.shl %a, %b : i4
  %one = hw.constant 1 : i4
  %odd = comb.or %b, %one : i4
  %1 = comb.divu %a, %odd : i4
  %low = comb.extract %a from 0 : (i4) -> i2
  %high = comb.extract %a from 2 : (i4) -> i2
  %2 = hw.array_create %low, %high, %i, %low : i2
  %3 = hw.array_get %2[%i] : !hw.array<4xi2>, i2
  hw.output %0, %1, %3 : i4, i4, i2
}
