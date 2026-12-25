// RUN: opt --technology=tests/technologies/several-multipliers --passes=map-cells,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @narrow(
// CHECK: hw.instance "product_0" @"$mul"<WIDTH: i32 = 9>
// CHECK-NOT: hw.instance
hw.module @narrow(in %a : i8, in %b : i8, out y : i16) {
  %c0 = hw.constant 0 : i8
  %0 = comb.concat %c0, %a : i8, i8
  %1 = comb.concat %c0, %b : i8, i8
  %p = comb.mul %0, %1 : i16
  hw.output %p : i16
}

// CHECK-LABEL: hw.module @middle(
// CHECK: hw.instance "product_0" @"$mul.1"<WIDTH: i32 = 18>
// CHECK-NOT: hw.instance
hw.module @middle(in %a : i16, in %b : i12, out y : i28) {
  %c0_i12 = hw.constant 0 : i12
  %c0_i16 = hw.constant 0 : i16
  %0 = comb.concat %c0_i12, %a : i12, i16
  %1 = comb.concat %c0_i16, %b : i16, i12
  %p = comb.mul %0, %1 : i28
  hw.output %p : i28
}

// CHECK-LABEL: hw.module @wide(
// CHECK: hw.instance "product_0" @"$mul_add_27x18"<ADDEND: i2 = 0>
// CHECK-NOT: hw.instance
hw.module @wide(in %a : i25, in %b : i17, out y : i42) {
  %c0_i17 = hw.constant 0 : i17
  %c0_i25 = hw.constant 0 : i25
  %0 = comb.concat %c0_i17, %a : i17, i25
  %1 = comb.concat %c0_i25, %b : i25, i17
  %p = comb.mul %0, %1 : i42
  hw.output %p : i42
}

// CHECK-LABEL: hw.module @rest(
// CHECK: hw.instance "product_0.0" @"$mul.1"<WIDTH: i32 = 18>
// CHECK: hw.instance "product_0.1" @"$mul"<WIDTH: i32 = 9>
// CHECK-NOT: hw.instance
// CHECK: comb.add
hw.module @rest(in %a : i25, in %b : i8, out y : i33) {
  %c0_i8 = hw.constant 0 : i8
  %c0_i25 = hw.constant 0 : i25
  %0 = comb.concat %c0_i8, %a : i8, i25
  %1 = comb.concat %c0_i25, %b : i25, i8
  %p = comb.mul %0, %1 : i33
  hw.output %p : i33
}

// CHECK-LABEL: hw.module @add(
// CHECK: hw.instance "product_0" @"$mul_add_27x18"<ADDEND: i2 = 1>
// CHECK-NOT: comb.add
hw.module @add(in %a : i25, in %b : i17, in %c : i42, out y : i42) {
  %c0_i17 = hw.constant 0 : i17
  %c0_i25 = hw.constant 0 : i25
  %0 = comb.concat %c0_i17, %a : i17, i25
  %1 = comb.concat %c0_i25, %b : i25, i17
  %p = comb.mul %0, %1 : i42
  %s = comb.add %p, %c : i42
  hw.output %s : i42
}
