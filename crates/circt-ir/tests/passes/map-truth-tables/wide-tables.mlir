// RUN: opt --technology=tests/technologies/wide-luts --passes=hw.module(convert-comb-to-synth),cover-luts,map-truth-tables,techmap{map=cells} %s | FileCheck %s

// CHECK-LABEL: hw.module @product_bit(
// CHECK-COUNT-2: @LUT6<
// CHECK:         [[LOW:%.+]] = hw.instance {{.*}} @MUXF7(
// CHECK-COUNT-2: @LUT6<
// CHECK:         [[HIGH:%.+]] = hw.instance {{.*}} @MUXF7(
// CHECK:         [[OUTPUT:%.+]] = hw.instance {{.*}} @MUXF8(I0: [[LOW]]: i1, I1: [[HIGH]]: i1,
// CHECK-NEXT:    hw.output [[OUTPUT]] : i1
hw.module @product_bit(in %a : i4, in %b : i4, out y : i1) {
  %0 = comb.mul %a, %b : i4
  %1 = comb.extract %0 from 3 : (i4) -> i1
  hw.output %1 : i1
}
