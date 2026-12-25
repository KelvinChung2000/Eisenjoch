(* techmap_celltype = "$alu" *)
module _80_alu (A, B, CI, BI, X, Y, CO);
	parameter A_SIGNED = 0;
	parameter B_SIGNED = 0;
	parameter A_WIDTH = 1;
	parameter B_WIDTH = 1;
	parameter Y_WIDTH = 1;

	input [A_WIDTH-1:0] A;
	input [B_WIDTH-1:0] B;
	input CI, BI;
	output [Y_WIDTH-1:0] X, Y, CO;

	wire [Y_WIDTH-1:0] AA, BB;
	\$pos #(.A_SIGNED(A_SIGNED), .A_WIDTH(A_WIDTH), .Y_WIDTH(Y_WIDTH)) A_conv (.A(A), .Y(AA));
	\$pos #(.A_SIGNED(B_SIGNED), .A_WIDTH(B_WIDTH), .Y_WIDTH(Y_WIDTH)) B_conv (.A(B), .Y(BB));

	wire [Y_WIDTH-1:0] addend = BB ^ {Y_WIDTH{BI}};
	assign X = AA ^ addend;
	assign Y = AA + addend + CI;
	assign CO = (AA & addend) | (X & ~Y);
endmodule

(* techmap_celltype = "$lcu" *)
module _80_lcu (P, G, CI, CO);
	parameter WIDTH = 1;

	input [WIDTH-1:0] P, G;
	input CI;
	output [WIDTH-1:0] CO;

	wire [WIDTH-1:0] either = G | P;
	wire [WIDTH-1:0] sum = either + G + CI;
	assign CO = G | (P & ~sum);
endmodule
