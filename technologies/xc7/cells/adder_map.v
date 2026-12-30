module \$adder #(
	parameter WIDTH = 4, FIRST = 0
) (
	input [WIDTH-1:0] A, B,
	input CARRY, CARRY_IN,
	output [WIDTH:0] Y,
	output CARRY_OUT
);
	wire [3:0] generated = A;
	wire [3:0] propagated = A ^ B;
	wire [3:0] sums, carries;
	CARRY4 _TECHMAP_REPLACE_ (
		.CYINIT(FIRST ? CARRY : 1'b0),
		.CI(FIRST ? 1'b0 : CARRY_IN),
		.DI(generated),
		.S(propagated),
		.O(sums),
		.CO(carries)
	);
	assign Y = {carries[WIDTH-1], sums[WIDTH-1:0]};
	assign CARRY_OUT = carries[3];
endmodule
