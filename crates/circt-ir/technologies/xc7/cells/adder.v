/// The part of a carry chain in one CARRY4.
module \$adder #(parameter WIDTH = 4) (
	input FIRST,
	input [WIDTH-1:0] A, B,
	input CARRY,
	(* chain_in *) input CARRY_IN,
	output [WIDTH:0] Y,
	(* chain_out *) output CARRY_OUT
);
	assign Y = A + B + (FIRST ? CARRY : CARRY_IN);
	assign CARRY_OUT = WIDTH == 4 ? Y[WIDTH] : 1'b0;
endmodule
