/// The MULADD of the DSP tile in the FABulous project template.
module \$mul_add (
	input A_REGS, B_REGS, C_REGS, OUTPUT_REGS, SIGNED, ACCUMULATES,
	input CLK, RST,
	input [7:0] A, B,
	input [19:0] C,
	output [19:0] Y
);
	reg [7:0] a_held, b_held;
	reg [19:0] c_held, sum_held;
	always @(posedge CLK) begin
		a_held <= A;
		b_held <= B;
		c_held <= C;
	end
	wire [7:0] a = A_REGS ? a_held : A;
	wire [7:0] b = B_REGS ? b_held : B;
	wire [19:0] c = C_REGS ? c_held : C;

	wire signed [19:0] product = $signed({SIGNED & a[7], a}) * $signed({SIGNED & b[7], b});
	wire [19:0] sum = product + (ACCUMULATES ? sum_held : c);
	always @(posedge CLK)
		if (RST) sum_held <= 0;
		else sum_held <= sum;
	assign Y = OUTPUT_REGS ? sum_held : sum;
endmodule
