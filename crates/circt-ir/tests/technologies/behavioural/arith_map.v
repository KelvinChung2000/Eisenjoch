(* techmap_celltype = "$adder" *)
module _70_place (
	input A, B, CARRY_IN,
	output Y, CARRY_OUT
);
	assign {CARRY_OUT, Y} = A + B + CARRY_IN;
endmodule

(* techmap_celltype = "$adder" *)
module _80_four_places #(
	parameter FIRST = 0
) (
	input [3:0] A, B,
	input CARRY, CARRY_IN,
	output [3:0] Y,
	output CARRY_OUT
);
	assign {CARRY_OUT, Y} = A + B + (FIRST ? CARRY : CARRY_IN);
endmodule

(* techmap_celltype = "$adder" *)
module _90_slice #(
	parameter WIDTH = 1, FIRST = 0
) (
	input [WIDTH-1:0] A, B,
	input CARRY, CARRY_IN,
	output [WIDTH:0] Y,
	output CARRY_OUT
);
	assign Y = A + B + (FIRST ? CARRY : CARRY_IN);
	assign CARRY_OUT = Y[WIDTH];
endmodule
