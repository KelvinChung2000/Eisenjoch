// RUN: opt --technology=../../technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @three(
// CHECK: [[V0:%.+]] = comb.concat %false, %a, %false : i1, i4, i1
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i2, %a : i2, i4
// CHECK-NEXT: [[V2:%.+]] = comb.add [[V0]], [[V1]] : i6
// CHECK-NEXT: [[V3:%.+]] = comb.concat %c0_i2, [[V2]] : i2, i6
// CHECK-NEXT: hw.output [[V3]] : i8
hw.module @three(in %a : i4, out y : i8) {
  %c0_i4 = hw.constant 0 : i4
  %c3_i8 = hw.constant 3 : i8
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.mul %0, %c3_i8 : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @seven(
// CHECK: [[V0:%.+]] = comb.concat %a, %c0_i3 : i4, i3
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i3, %a : i3, i4
// CHECK-NEXT: [[V2:%.+]] = comb.sub [[V0]], [[V1]] : i7
// CHECK-NEXT: [[V3:%.+]] = comb.concat %false, [[V2]] : i1, i7
// CHECK-NEXT: hw.output [[V3]] : i8
hw.module @seven(in %a : i4, out y : i8) {
  %c0_i4 = hw.constant 0 : i4
  %c7_i8 = hw.constant 7 : i8
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.mul %0, %c7_i8 : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @trailing_zeros(
// CHECK: [[V0:%.+]] = comb.concat %a, %c0_i2 : i4, i2
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i2, %a : i2, i4
// CHECK-NEXT: [[V2:%.+]] = comb.add bin [[V0]], [[V1]] : i6
// CHECK-NEXT: [[V3:%.+]] = comb.concat [[V2]], %c0_i2 : i6, i2
// CHECK-NEXT: hw.output [[V3]] : i8
hw.module @trailing_zeros(in %a : i4, out y : i8) {
  %c0_i4 = hw.constant 0 : i4
  %c20_i8 = hw.constant 20 : i8
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.mul bin %0, %c20_i8 : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @no_overlap(
// CHECK: [[V0:%.+]] = comb.concat %c0_i2, %a, %c0_i2, %a : i2, i2, i2, i2
// CHECK-NEXT: hw.output [[V0]] : i8
hw.module @no_overlap(in %a : i2, out y : i8) {
  %c0_i6 = hw.constant 0 : i6
  %c17_i8 = hw.constant 17 : i8
  %0 = comb.concat %c0_i6, %a : i6, i2
  %1 = comb.mul %0, %c17_i8 : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @balanced(
// CHECK: [[V0:%.+]] = comb.concat %false, %a, %c0_i2 : i1, i4, i2
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i3, %a : i3, i4
// CHECK-NEXT: [[V2:%.+]] = comb.add [[V0]], [[V1]] : i7
// CHECK-NEXT: [[V3:%.+]] = comb.concat [[V2]], %c0_i5 : i7, i5
// CHECK-NEXT: [[V4:%.+]] = comb.concat %c0_i5, [[V2]] : i5, i7
// CHECK-NEXT: [[V5:%.+]] = comb.add [[V3]], [[V4]] : i12
// CHECK-NEXT: hw.output [[V5]] : i12
hw.module @balanced(in %a : i4, out y : i12) {
  %c0_i8 = hw.constant 0 : i8
  %c165_i12 = hw.constant 165 : i12
  %0 = comb.concat %c0_i8, %a : i8, i4
  %1 = comb.mul %0, %c165_i12 : i12
  hw.output %1 : i12
}

// CHECK-LABEL: hw.module @minus_one(
// CHECK: [[V0:%.+]] = comb.sub %c0_i4, %a : i4
// CHECK-NEXT: hw.output [[V0]] : i4
hw.module @minus_one(in %a : i4, out y : i4) {
  %c-1_i4 = hw.constant -1 : i4
  %0 = comb.mul %a, %c-1_i4 : i4
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @minus_three(
// CHECK: [[V0:%.+]] = comb.extract %a from 0 : (i4) -> i2
// CHECK-NEXT: [[V1:%.+]] = comb.concat [[V0]], %c0_i2 : i2, i2
// CHECK-NEXT: [[V2:%.+]] = comb.sub %a, [[V1]] : i4
// CHECK-NEXT: hw.output [[V2]] : i4
hw.module @minus_three(in %a : i4, out y : i4) {
  %c-3_i4 = hw.constant -3 : i4
  %0 = comb.mul %a, %c-3_i4 : i4
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @zero(
// CHECK: hw.output %c0_i4 : i4
hw.module @zero(in %a : i4, out y : i4) {
  %c4_i4 = hw.constant 4 : i4
  %0 = comb.mul %a, %c4_i4, %c4_i4 : i4
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @narrow_adders_in_a_wide_word(
// CHECK: [[V0:%.+]] = comb.concat %false, %a, %c0_i2 : i1, i8, i2
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i3, %a : i3, i8
// CHECK-NEXT: [[V2:%.+]] = comb.add [[V0]], [[V1]] : i11
// CHECK-NEXT: [[V3:%.+]] = comb.concat %false, %a, %false : i1, i8, i1
// CHECK-NEXT: [[V4:%.+]] = comb.concat %c0_i2, %a : i2, i8
// CHECK-NEXT: [[V5:%.+]] = comb.add [[V3]], [[V4]] : i10
// CHECK-NEXT: [[V6:%.+]] = comb.concat [[V2]], %c0_i5 : i11, i5
// CHECK-NEXT: [[V7:%.+]] = comb.concat %c0_i6, [[V5]] : i6, i10
// CHECK-NEXT: [[V8:%.+]] = comb.add [[V6]], [[V7]] : i16
// CHECK-NEXT: [[V9:%.+]] = comb.concat %c0_i12, [[V8]] : i12, i16
// CHECK-NEXT: hw.output [[V9]] : i28
hw.module @narrow_adders_in_a_wide_word(in %a : i8, out y : i28) {
  %c0_i20 = hw.constant 0 : i20
  %c163_i28 = hw.constant 163 : i28
  %0 = comb.concat %c0_i20, %a : i20, i8
  %1 = comb.mul %0, %c163_i28 : i28
  hw.output %1 : i28
}

// CHECK-LABEL: hw.module @signed(
// CHECK: [[V0:%.+]] = comb.extract %a from 5 : (i6) -> i1
// CHECK-NEXT: [[V1:%.+]] = comb.concat [[V0]], %a, %c0_i2 : i1, i6, i2
// CHECK-NEXT: [[V2:%.+]] = comb.replicate [[V0]] : (i1) -> i3
// CHECK-NEXT: [[V3:%.+]] = comb.concat [[V2]], %a : i3, i6
// CHECK-NEXT: [[V4:%.+]] = comb.add [[V1]], [[V3]] : i9
// CHECK-NEXT: [[V5:%.+]] = comb.extract [[V4]] from 8 : (i9) -> i1
// CHECK-NEXT: [[V6:%.+]] = comb.concat [[V5]], [[V4]] : i1, i9
// CHECK-NEXT: [[V7:%.+]] = comb.sub %c0_i10, [[V6]] : i10
// CHECK-NEXT: [[V8:%.+]] = comb.extract [[V7]] from 9 : (i10) -> i1
// CHECK-NEXT: [[V9:%.+]] = comb.replicate [[V8]] : (i1) -> i6
// CHECK-NEXT: [[V10:%.+]] = comb.concat [[V9]], [[V7]] : i6, i10
// CHECK-NEXT: hw.output [[V10]] : i16
hw.module @signed(in %a : i6, out y : i16) {
  %sign = comb.extract %a from 5 : (i6) -> i1
  %signs = comb.replicate %sign : (i1) -> i10
  %c-5_i16 = hw.constant -5 : i16
  %0 = comb.concat %signs, %a : i10, i6
  %1 = comb.mul %0, %c-5_i16 : i16
  hw.output %1 : i16
}

// CHECK-LABEL: hw.module @slowest(
// CHECK: [[V0:%.+]] = comb.mul %a, %b : i32
// CHECK-NEXT: hw.output [[V0]] : i32
hw.module @slowest(in %a : i32, in %b : i32, out y : i32) {
  %0 = comb.mul %a, %b : i32
  hw.output %0 : i32
}
