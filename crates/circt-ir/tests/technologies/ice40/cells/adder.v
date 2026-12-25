/// A place of a carry chain. The first one takes its carry from a net.
module \$adder (
	input FIRST,
	input A, B, CARRY, CARRY_IN,
	output [1:0] Y,
	output CARRY_OUT
);
	assign Y = A + B + (FIRST ? CARRY : CARRY_IN);
	assign CARRY_OUT = Y[1];
endmodule
