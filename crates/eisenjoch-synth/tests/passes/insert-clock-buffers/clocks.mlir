// RUN: opt --technology=../../technologies/xc7 --passes=insert-clock-buffers,insert-clock-buffers,techmap{map=cells} %s | FileCheck %s

hw.module.extern @FDRE<INIT: i1>(in %c "C" : i1, in %ce "CE" : i1, in %d "D" : i1, in %r "R" : i1, out "Q" : i1)
hw.module.extern @BUFG(in %i "I" : i1, out "O" : i1)

// The parent buffers the clock of a module below the top.
// CHECK-LABEL: hw.module @child(
// CHECK-NOT: @BUFG
// CHECK: hw.instance "q" @FDRE<INIT: i1 = false>(C: %clock: i1,
hw.module @child(in %clock : i1, in %d : i1, out q : i1) {
  %one = hw.constant 1 : i1
  %zero = hw.constant 0 : i1
  %q = hw.instance "q" @FDRE<INIT: i1 = 0>(C: %clock: i1, CE: %one: i1, D: %d: i1, R: %zero: i1) -> (Q: i1)
  hw.output %q : i1
}

// Pins of one net share a buffer, and a net keeps the buffer that it has. A data pin on
// the clock net does not move.
// CHECK-LABEL: hw.module @top(
// CHECK: [[OWN:%.+]] = hw.instance "own" @BUFG(I: %b: i1) -> (O: i1)
// CHECK: [[SHARED:%.+]] = hw.instance "clock_buffer_0" @BUFG(I: %a: i1) -> (O: i1)
// CHECK: hw.instance "u" @child(clock: [[SHARED]]: i1, d: %d: i1)
// CHECK: hw.instance "p" @FDRE<INIT: i1 = false>(C: [[SHARED]]: i1, CE: %{{.+}}: i1, D: %a: i1,
// CHECK: hw.instance "r" @FDRE<INIT: i1 = false>(C: [[OWN]]: i1,
// CHECK-NOT: @BUFG(I
hw.module @top(in %a : i1, in %b : i1, in %d : i1, out x : i1, out y : i1, out z : i1) {
  %one = hw.constant 1 : i1
  %zero = hw.constant 0 : i1
  %own = hw.instance "own" @BUFG(I: %b: i1) -> (O: i1)
  %x = hw.instance "u" @child(clock: %a: i1, d: %d: i1) -> (q: i1)
  %y = hw.instance "p" @FDRE<INIT: i1 = 0>(C: %a: i1, CE: %one: i1, D: %a: i1, R: %zero: i1) -> (Q: i1)
  %z = hw.instance "r" @FDRE<INIT: i1 = 0>(C: %own: i1, CE: %one: i1, D: %d: i1, R: %zero: i1) -> (Q: i1)
  hw.output %x, %y, %z : i1, i1, i1
}
